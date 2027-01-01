#include "BrawlBodies.h"
#include "Avatars.h"

#include "sk/net/Protocol.h"

#include "BoneWriteRules.h"
#include "FlinchRules.h"
#include "FightKnockRules.h"
#include "Gates.h"
#include "KnockHoldRules.h"
#include "Net.h"
#include "Npcs.h"
#include "Quests.h"
#include "Replica.h"
#include "ServerMadeRules.h"
#include "Spawns.h"
#include "sim/sk_body.h"
#include "Unresolved.h"

#include <algorithm>
#include <array>
#include <atomic>
#include <chrono>
#include <numeric>
#include <cmath>
#include <deque>
#include <format>
#include <limits>
#include <map>
#include <mutex>
#include <set>
#include <string>
#include <unordered_map>
#include <utility>
#include <vector>

// docs/design/brawl.md "Server ragdolls". Rules from Brawl.cpp: L1 no engine pointer kept across frames, L2 no reference
// taken on an engine Havok object (smart pointers live inside one call), L4 only the main thread calls the engine, L5
// validate then act in the same frame and world.

namespace shieldkin::brawl::bodies
{
	namespace
	{
		constexpr float            kGameToHavok = 0.0142875f;
		using SClock = std::chrono::steady_clock;
		const SClock::time_point g_epoch = SClock::now();
		double                   Now() { return std::chrono::duration<double>(SClock::now() - g_epoch).count(); }

		std::mutex                    g_lock;  // the inbox only
		std::deque<std::vector<std::uint8_t>> g_inbox;
		bool                          g_newRun = false;  // (under g_lock) a new run of the server: the view starts again
		SkBodyView*                   g_view = nullptr;  // game thread only

		// a rigid body of the engine's ragdoll and the server node it follows: the body's frame in the node's frame
		// (measured when the actor was taken over, from the engine's own consistent ragdoll), game units
		struct Link
		{
			std::uint32_t   rb{};
			std::uint32_t   node{};
			std::string     name;  // the bone node's name (the pose check checks the node it finds by it: L1)
			std::vector<std::uint16_t> path;  // the node's child indices from the actor's 3D root (indices, not pointers: L1)
			RE::NiMatrix3   rot;
			RE::NiPoint3    off;
			int             anim{ -1 };  // its bone in the graph's animation skeleton (BoneWrite), by name; -1: none
		};

		// one linked bone's pose-check statistics (game units)
		struct BoneErr
		{
			double        node{}, nodeMax{};  // the rendered bone node against the streamed pose for this frame
			double        body{};             // the engine's body against where our last write and velocity sent it
			double        map{};              // the rendered node against the node the engine's own body implies
			RE::NiPoint3  vec{};              // the node error's sum in the node's frame (a constant part = an offset)
			std::uint64_t n{};
			double        rot{}, rotMax{};    // BoneWrite: the rendered bone's world rotation against the server's, degrees
			std::uint64_t rotN{};
		};

		struct Driven
		{
			std::uint32_t     form{};
			const void*       world{};  // compared only (a world change drops the links)
			std::vector<Link> links;
			bool              asked{};  // PushActorAway asked (a knocked-down living actor, or a corpse alive here)
			double            since{};
			std::uint64_t     frames{};
			double            askedAt{ -1.0 };  // when (this game's clock; < 0 never): KnockHoldRules.h EngineRagdoll
			int               asks{};           // (r1071, KnockHoldRules.h ReaskAfter) how often, and whether the engine took the last one
			bool              taken{};
			// (round 17, KnockHoldRules.h ReplayLag) a late link plays the stream from its first tick: the lag at the link, and when
			double            replayLag0{};
			double            linkedAt{ -1.0 };
			// the pose check (the view gym's ragdoll proof): every frame, where the engine put the bone nodes (its step
			// from our last write, with the streamed velocities) against the streamed pose for this frame
			double                 errSum{}, errMax{};
			std::uint64_t          errN{};
			double                 rotSum{}, rotMax{};  // BoneWrite: rotation error, degrees (bones it wrote only)
			std::uint64_t          rotN{};
			double                 nextReport{};
			std::vector<BoneErr>   bones;     // by link
			std::vector<RE::NiPoint3> wrote, wroteVel;  // by link: the body position we wrote and its velocity (game units)
			double                 wroteAt{};
			int                    knock{ -1 };  // the engine's knock state last seen (logged on change)
			bool                   knocked{};    // the server streams it knocked down (not dead)
			// the pose check's frames by the engine's knock state (KnockHoldRules.h Classify): judged (down, or dead),
			// skipped (the lead-in), and the engine up while the server still holds it down (a failure by itself)
			std::uint64_t          judged{}, skipped{}, earlyUp{};
			bool                   unrestrained{};  // we lifted the puppet's restraint to knock it down (put back after)
			bool                   lifeLogged{};    // its life state at the knock-down logged (the melee scenes' agreement check)
			std::uint64_t          streamFirst{};   // (round 18, KnockHoldRules.h EndedThenReknocked) the stream's first tick when it linked here
			float                  linkUs{};     // the one-off link-up's time (kept out of the per-frame cost)
			std::vector<Link>      linkRead;     // the link-up's offsets read the frame before (taken when two frames agree: ReadLink)
			int                    linkTries{};
			int                    waitWhy{ -1 };  // why it waits (logged on change): bit 0 no body in the world, 1 dead here, 2 knock state 0
			// BoneWrite (stage 2): the animation skeleton's parent table (copied at link-up), and the pose each linked bone
			// was told for the frame now on screen (the pose check compares the rendered bone with it)
			std::vector<std::int16_t> parents;
			std::array<int, 4>        feet{ -1, -1, -1, -1 };  // (round 32, GetUpFeet) the animation skeleton's feet and calves (BoneWriteRules.h FloorContact)
			std::vector<RE::NiPoint3> shown;
			std::vector<RE::NiMatrix3> shownRot;
			// the skeleton scale check (BoneWriteRules.h LengthRatio): by link, the link of its parent bone (-1: none
			// streamed) and its bone's reference local translation (model units); the ratios' sum, count and range
			std::vector<int>                  parentLink;
			std::vector<std::array<float, 3>> refT;
			double                            scaleSum{};
			std::uint64_t                     scaleN{};
			float                             scaleMin{ 1e9f }, scaleMax{};
			// the entry blend (LinkBlend, KnockHoldRules.h LinkWeight): by stream node, the pose this game drew on the link
			// frame (the animation's), blended out over the stream's first kLinkBlend seconds; empty when done or off
			std::vector<SkNode>               from;
			std::vector<SkNode>               at;  // (round 15, OffsetBone) the stream on the blend's first frame: the gap is from - at
			std::vector<char>                 atSet;
			float                             fromGap{ -1.0f };  // the largest bone gap animation -> stream at the blend's start (units)
			// (round 15) the bone targets last published (the stream's last pose here): blended out into the engine's get-up after the end
			std::vector<bonewrite::Target>    lastTargets;
			// (round 36, GetUpHold) the stream's nodes last put on the engine's bodies: held on them after the `end` until the clip starts
			std::vector<SkNode>               lastNodes;
		};
		std::map<std::uint32_t, Driven> g_driven;  // by the server's entity id
		std::uint64_t                   g_drivenFrames = 0, g_waiting = 0, g_noNames = 0, g_handBacks = 0;
		std::uint64_t                   g_itemFrames = 0, g_itemsUnplaced = 0, g_displayPlaced = 0, g_displayRemoved = 0;
		// The hand-back hold (KnockHoldRules.h HoldDone; ragdoll.md "Blend and sync, round 12"): every knocked body handed back,
		// whatever its restraint, until the server's get-up end; the puppet's restraint back on after it if we lifted it
		struct Hold
		{
			double        since{};     // this game's clock when the server's `end` handed it back
			std::uint64_t getupEnd{};  // the server tick its get-up ends at (the `end`'s get-up field; 0 none)
			bool          restrain{};  // we lifted the puppet's restraint for the knock-down: back on at the hold's end
			std::uint64_t endTick{};   // (round 15) the server tick of its `end` (the get-up's start: WarpWeight, GetUpBlendWeight)
			int           side{ -1 };  // (round 35) the server's get-up clip from its `end`: 1 from his back, 0 from his front, -1 not sent
			std::vector<std::int16_t>      parents;      // (round 15) the animation skeleton's parents and the stream's last pose,
			std::vector<bonewrite::Target> lastTargets;  // blended out into the engine's get-up over kGetUpBlend (ApplyBlend)
			bool                           blendLogged{};
			double                         clipTick = -1.0;  // (round 16) the server tick shown at this game's first clip frame
			std::array<int, 4>             feet{ -1, -1, -1, -1 };  // (round 32, GetUpFeet) the feet and calves held on the floor through the clip
			int                            feetFrames{};  // frames the get-up's pose was published for the floor (its log at the hand-back)
			// (round 36, GetUpHold; KnockHoldRules.h HoldLastPose) the links and the stream's last nodes, put on the engine's bodies at
			// rest from the `end` until this game's clip starts; the frames held, and whether its end was logged
			std::vector<Link>              poseLinks;
			std::vector<SkNode>            poseNodes;
			int                            poseFrames{};
			bool                           poseLogged{};
			double                         clipEndTick = -1.0;  // (round 36) the server tick shown when the engine's clip ended here (state 0)
		};
		std::map<RE::FormID, Hold>      g_restore;  // actors (local ids) handed back and held for the engine's get-up
		double                          g_shownTick = -1.0;  // the server tick this game shows (this frame's; < 0 none)
		std::vector<float>              g_costUs;  // this module's time per frame while it drives a body (the pose check's cost)
		float                           g_traceUs = 0.0f;  // this frame's sync trace (BodyTrace, a log for the gym): not the renderer's cost
		bool                            g_linkFrame = false;  // a one-off link-up ran this frame
		// the drivers of the ragdolls we drive, published each frame for the driveToPose hook (compared only)
		std::array<std::atomic<std::uintptr_t>, 32> g_drivers{};
		std::vector<std::uintptr_t>                 g_frameDrivers;
		// BoneWrite: per graph (its address compared only), the bones to put at the server's pose this frame, published by
		// Update for the post-physics node-write hook (job threads; under the lock)
		struct BonePub
		{
			std::uintptr_t                   graph{};
			std::vector<std::int16_t>        parents;
			std::vector<bonewrite::Target>   targets;
			std::vector<flinch::Turn>        turns;  // Flinch (stage 5): the struck bones' turns now, after the targets
			float                            weight{ 1.0f };  // (round 15) the targets' share over the engine's own pose (ApplyBlend)
			float                            floorZ{ std::numeric_limits<float>::quiet_NaN() };  // (round 32, GetUpFeet) the floor under the get-up (NaN: none)
			std::array<int, 4>               feet{ -1, -1, -1, -1 };  // its contact bones: the feet, then the calves
			// (round 33, RecoverPlace) the actor's place when published: the model frame's origin at the draw (NaN: not known)
			std::array<float, 3>             place{ std::numeric_limits<float>::quiet_NaN(), 0.0f, 0.0f };
			std::uint8_t                     kind{};  // (round 28, the stats' writes by site) 0 a knock-down's or corpse's stream, 1 a recovery, 2 the get-up's blend out, 3 a flinch only
			// (animwrite-2) set by the node-write hooks (under g_boneLock): the engine wrote this graph's nodes this frame at some site
			// (posed), and our rewrite changed them (wrote). An actor this game does not see is not posed at all (no site runs for it)
			bool                             posed{ false }, wrote{ false };
		};
		std::mutex                                  g_boneLock;
		std::vector<BonePub>                        g_bones, g_frameBones;
		std::array<std::atomic<std::uintptr_t>, 32> g_boneGraphs{};
		std::atomic<std::uint64_t>                  g_boneWrites{ 0 }, g_boneRefused{ 0 };
		// (round 32, GetUpFeet) get-up frames FloorContact lowered, and the largest drop (tenths of a unit), since the last hand-back's log
		std::atomic<std::uint64_t>                  g_feetLowered{ 0 }, g_feetMaxDrop{ 0 };
		// (round 33, RecoverPlace) the engine's stored worldFromModel (graph+0x148) against the actor's place at each write, by
		// BonePub::kind: writes, writes more than 0.5 units off, the gap's sum and largest (tenths of a unit), writes moved to the place
		struct FrameGap
		{
			std::uint64_t writes{}, off{}, sum10{}, max10{}, moved{};
		};
		std::array<FrameGap, 4>                     g_frameGaps{};  // under g_boneLock
		// (round 33) the last write per graph, for the trace: the frame number it happened in, its frame's gap (under g_boneLock)
		struct LastWrite
		{
			std::uintptr_t graph{};
			std::uint64_t  frame{};
			float          gap{};
			int            site{ -1 };
			// (round 40, GetUpFrame) the last stored frame that was at his place, and its frame number: the get-up's first frame's
			// rotation (BoneWriteRules.h AtDrawFrame)
			bonewrite::Qs  good{};
			std::uint64_t  goodFrame{};
		};
		std::atomic<std::uint64_t>                  g_frameRebuilt{ 0 };  // (round 40) get-up blend writes put in the rebuilt frame
		std::array<LastWrite, 32>                   g_lastWrites{};
		std::atomic<std::uint64_t>                  g_frameNo{ 0 };
		// (round 28) the writes that landed, by node-write site (0 post-physics, 1 generated pose, 2 kept pose) x BonePub::kind: which
		// site actually carries a flinch, a get-up blend and a recovery on an animated actor
		std::array<std::atomic<std::uint64_t>, 12>  g_siteWrites{};
		// (animwrite-2) the flinch's frames by what the engine did with the actor's nodes: posed at some node-write site and our turn
		// written (drawn), posed and not written (missed: a bug, the tenet's check), or not posed (the engine skipped this actor's
		// node write that frame: not drawn on this screen by anyone, e.g. out of this game's view). batch-1125-1712: Bjorn and Freya,
		// 1000 units off at the hub, never posed Orgnar while the host, aimed at him, posed and wrote every frame
		std::uint64_t                               g_flinchPosed = 0, g_flinchWritten = 0, g_flinchUnposed = 0;
		// the actors the server holds knocked down here, and those its `end` released (within the release window),
		// published each frame for the knock state's still-test hook (compared only, never dereferenced)
		std::array<std::atomic<std::uintptr_t>, 32> g_held{}, g_released{};
		// the actors whose engine knock-down we asked for and the engine has not yet begun (form ids; KnockAsked)
		std::array<std::atomic<std::uint32_t>, 32> g_asked{};
		std::vector<std::uint32_t>                  g_frameAsked;
		std::vector<std::uintptr_t>                 g_frameHeld, g_frameReleased;
		std::atomic<std::uint64_t>                  g_heldTests{ 0 }, g_releasedTests{ 0 };
		// actors (local ids) a server `end` handed back from a knock-down: when, and whether the engine's get-up was seen
		struct Release
		{
			double at{};
			bool   seen{};
		};
		std::map<RE::FormID, Release> g_release;
		std::atomic<std::uint64_t>                  g_skippedDrives{ 0 };

		// Flinch (stage 5, FlinchRules.h): the server's Rock hits on loaded actors here (bodies::Rock, the server's one source since the
		// Flinch gate's retirement, r882), queued and turned into kicks on the game thread; each frame the actors still flinching publish their turns
		// for the node write (WriteBones). Local and cosmetic: nothing is sent, the actor, its capsule and its ragdoll never move.
		struct FlinchHit
		{
			RE::ObjectRefHandle target, cause;
			RE::FormID          source{};
			bool                power{};
			int                 weapon{ -1 };  // the class when known (the server's hit: flinch::Weapon), else from `source`
			float               rockDeg{ -1.0f };  // the server's Rock: its peak (degrees) and its lurch's heading (radians)
			float               rockBearing{};
		};
		struct Flinching
		{
			flinch::Actor             kicks;
			std::vector<std::int16_t> parents;
			int                       bone{ -1 };  // the struck bone (the upper spine), its parent in `parents`
		};
		std::mutex                          g_flinchLock;  // the queue only
		std::vector<FlinchHit>              g_flinchHits;
		std::map<RE::FormID, Flinching>     g_flinch;      // game thread
		double                              g_flinchAt = -1.0;
		std::uint64_t                       g_flinchKicks = 0, g_flinchFrames = 0;
		constexpr const char*               kFlinchBone = "NPC Spine2 [Spn2]";

		// (r882) the Flinch gate is retired: this game no longer reads an engine hit into a flinch (FlinchSink, WeaponOf, bodies::Flinch
		// gone); every flinch is the server's Rock, the same on every screen (r880 category 7)

		// the actor's active behaviour graph, validated in this frame (no pointer kept)
		RE::BShkbAnimationGraph* GraphOf(RE::Actor* a_actor, RE::BSTSmartPointer<RE::BSAnimationGraphManager>& a_mgr)
		{
			if (!a_actor || a_actor->IsDeleted() || a_actor->IsDisabled() || !a_actor->Is3DLoaded() || !a_actor->Get3D() || !a_actor->GetAnimationGraphManager(a_mgr) || !a_mgr) {
				return nullptr;
			}
			auto&      graphs = a_mgr->graphs;
			const auto idx = a_mgr->GetRuntimeData().activeGraph;
			return graphs.empty() || idx >= graphs.size() || !graphs[idx] ? nullptr : graphs[idx].get();
		}

		bool DrivenHere(RE::FormID a_local);

		// Game thread, once a frame: the queued hits become kicks, the kicks age, and each flinching actor publishes its turns
		void FlinchFrame()
		{
			std::vector<FlinchHit> hits;
			{
				std::scoped_lock l(g_flinchLock);
				hits.swap(g_flinchHits);
			}
			const double now = Now();
			const float  dt = g_flinchAt < 0.0 ? 0.0f : static_cast<float>((std::min)(0.1, now - g_flinchAt));
			g_flinchAt = now;
			if (!gates::Get().rock) {
				g_flinch.clear();
				return;
			}
			auto* player = RE::PlayerCharacter::GetSingleton();
			for (const auto& h : hits) {
				auto tp = h.target.get();
				auto cp = h.cause.get();
				auto* a = tp ? tp->As<RE::Actor>() : nullptr;
				if (!a || !cp || a == player || a->IsDead() || DrivenHere(a->GetFormID())) {
					continue;  // (the player's own body is the headset's; a body the server's ragdoll drives does not flinch)
				}
				RE::BSTSmartPointer<RE::BSAnimationGraphManager> mgr;
				auto* graph = GraphOf(a, mgr);
				auto* setup = graph ? graph->characterInstance.setup.get() : nullptr;
				const auto* skel = setup ? setup->animationSkeleton.get() : nullptr;
				if (!skel || skel->parentIndices.size() < skel->bones.size()) {
					continue;
				}
				auto& f = g_flinch[a->GetFormID()];
				if (f.bone < 0) {
					for (int b = 0; b < static_cast<int>(skel->bones.size()); ++b) {
						if (const char* n = skel->bones[b].name.c_str(); n && std::string_view(n) == kFlinchBone) {
							f.bone = b;
							break;
						}
					}
					f.parents.assign(skel->parentIndices.begin(), skel->parentIndices.end());
				}
				if (f.bone <= 0) {
					g_flinch.erase(a->GetFormID());
					continue;  // (no upper spine: not a humanoid skeleton; never the root)
				}
				if (h.rockDeg < 0.0f) {
					continue;  // (r882: only the server's Rock makes a flinch; the retired Flinch gate's local reading is gone)
				}
				// the server's Rock: its heading and size, never what this game sees of the attacker
				{
					const flinch::V3 o{ 0.0f, 0.0f, 0.0f };
					f.kicks.Hit(f.bone, f.parents[f.bone], false, flinch::Axis(o, o, flinch::HeadingDir(h.rockBearing)), h.rockDeg);
					if (g_flinchKicks++ < 50) {
						logger::info("bodies: {:08X} rock: bone {} and its parent tip toward heading {:.2f} rad, up to {:.1f} deg", a->GetFormID(), f.bone, h.rockBearing, h.rockDeg);
					}
				}
			}
			for (auto it = g_flinch.begin(); it != g_flinch.end();) {
				auto& f = it->second;
				f.kicks.Advance(dt);
				auto* a = RE::TESForm::LookupByID<RE::Actor>(it->first);
				RE::BSTSmartPointer<RE::BSAnimationGraphManager> mgr;
				auto* graph = a && !DrivenHere(it->first) ? GraphOf(a, mgr) : nullptr;
				if (f.kicks.Idle() || !graph) {
					it = g_flinch.erase(it);
					continue;
				}
				BonePub pub;
				pub.graph = reinterpret_cast<std::uintptr_t>(graph);
				pub.parents = f.parents;
				pub.turns = f.kicks.Turns();
				pub.kind = 3;
				pub.place = { a->GetPositionX(), a->GetPositionY(), a->GetPositionZ() };  // (round 33: logged only)
				g_frameBones.push_back(std::move(pub));
				++g_flinchFrames;
				++it;
			}
		}

		void PublishDrivers()
		{
			g_frameNo.fetch_add(1, std::memory_order_relaxed);
			std::size_t k = 0;
			for (; k < g_frameDrivers.size() && k < g_drivers.size(); ++k) {
				g_drivers[k].store(g_frameDrivers[k], std::memory_order_relaxed);
			}
			for (; k < g_drivers.size(); ++k) {
				g_drivers[k].store(0, std::memory_order_relaxed);
			}
			const auto put = [](auto& a_slots, const std::vector<std::uintptr_t>& a_from) {
				std::size_t i = 0;
				for (; i < a_from.size() && i < a_slots.size(); ++i) {
					a_slots[i].store(a_from[i], std::memory_order_relaxed);
				}
				for (; i < a_slots.size(); ++i) {
					a_slots[i].store(0, std::memory_order_relaxed);
				}
			};
			put(g_held, g_frameHeld);
			{
				std::size_t i = 0;
				for (; i < g_frameAsked.size() && i < g_asked.size(); ++i) {
					g_asked[i].store(g_frameAsked[i], std::memory_order_relaxed);
				}
				for (; i < g_asked.size(); ++i) {
					g_asked[i].store(0, std::memory_order_relaxed);
				}
				g_frameAsked.clear();
			}
			put(g_released, g_frameReleased);
			std::vector<std::uintptr_t> graphs;
			for (const auto& b : g_frameBones) {
				graphs.push_back(b.graph);
			}
			{
				std::scoped_lock l(g_boneLock);
				for (const auto& b : g_bones) {  // (the frame that ends: what the hooks did with each flinch)
					if (b.kind == 3 && !b.turns.empty()) {
						++(b.posed ? (b.wrote ? g_flinchWritten : g_flinchPosed) : g_flinchUnposed);
					}
				}
				g_bones.swap(g_frameBones);
			}
			g_frameBones.clear();
			put(g_boneGraphs, graphs);
		}
		// (r1018, RegionServerMade) The id an actor of the server's has in this game: for a character the server made, its body's own (the maps
		// here and the callers' actors are keyed by it); without a body, or off, the server's number, which no actor here has.
		RE::FormID HereId(std::uint32_t a_serverForm)
		{
			if (servermade::ViaSpawns(gates::Get().regionServerMade, a_serverForm)) {
				const auto* a = spawns::Lookup(a_serverForm);
				return a ? a->GetFormID() : a_serverForm;
			}
			return spawns::ShownForm(quests::ToLocal(a_serverForm));  // (r1100: a placed one this game shows by a body made for it)
		}
		// ... of an id a caller has, a list's or this game's own (never mapped twice)
		RE::FormID OwnId(RE::FormID a_id) { return servermade::Made(a_id) ? HereId(a_id) : spawns::ShownForm(a_id); }

		bool DrivenHere(RE::FormID a_local)
		{
			a_local = OwnId(a_local);
			for (const auto& [e, d] : g_driven) {
				if (d.form && HereId(d.form) == a_local && !d.links.empty()) {
					return true;
				}
			}
			return false;
		}

		// The engine's knock-down asked for (PushActorAway from our player, a token force: the server's pose or word decides the rest). Passed by
		// PuppetNoLocalKnock and lifted by KnockLiftInCall while his id is in g_asked
		void AskEngineKnock(RE::Actor* a_actor, std::uint32_t a_wireForm)
		{
			sk::net::EngineCmd c;
			c.native = "ObjectReference.PushActorAway", c.target = 0x14;
			sk::net::CmdArg who, force;
			// (r1011: a copy of a character the server made has no form of the server's number: by its own)
			who.kind = sk::net::CmdArg::Kind::kForm, who.form = servermade::NetId(a_wireForm) ? a_actor->GetFormID() : a_wireForm, who.str = "Actor";
			force.kind = sk::net::CmdArg::Kind::kFloat, force.f = 0.1f;
			c.args = { who, force };
			// (published at once: the VM may run the push before this frame's publication)
			g_frameAsked.push_back(a_actor->GetFormID());
			for (auto& f : g_asked) {
				std::uint32_t z = 0;
				if (f.compare_exchange_strong(z, a_actor->GetFormID(), std::memory_order_relaxed)) {
					break;
				}
			}
			quests::OnCommand(std::move(c));
		}

		// (r979, [Experimental] FightKnock; FightKnockRules.h) the server's knock-downs of the foes it fights: no ragdoll stream, the engine's own
		struct FightKnock
		{
			knock::FightKnockWord word;
			double                at{ 0.0 }, askedAt{ -1.0 };
			int                   asks{ 0 };       // (r1071, KnockHoldRules.h ReaskAfter)
			bool                  taken{ false };
			int                   ks{ -1 };
			RE::FormID            local{ 0 };  // (r1011) his form id here, once he is here (a server-made one's word names his NetId)
		};
		std::vector<knock::FightKnockWord> g_fightKnockIn;  // (under g_lock)
		std::map<RE::FormID, FightKnock>   g_fightKnocks;   // local form (a server-made one: his NetId) -> the knock shown now (game thread)

		// Game thread, each frame after g_frameHeld and g_frameReleased were cleared
		void FightKnocksFrame(double a_now)
		{
			std::vector<knock::FightKnockWord> in;
			{
				std::scoped_lock l(g_lock);
				in.swap(g_fightKnockIn);
			}
			for (const auto& w : in) {
				g_fightKnocks[quests::ToLocal(w.form)] = FightKnock{ w, a_now };
			}
			for (auto it = g_fightKnocks.begin(); it != g_fightKnocks.end();) {
				auto& k = it->second;
				auto* a = spawns::ActorOf(k.word.form);
				if (!a || !a->Is3DLoaded()) {
					unresolved::Ref("fight knock", k.word.form, unresolved::kAnyActor, "held for the fall's seconds, then over", true);
					it = a_now - k.at > k.word.secs || k.askedAt >= 0.0 ? g_fightKnocks.erase(it) : std::next(it);  // (it may load in time)
					continue;
				}
				const bool hooked = REL::Module::IsVR() && gates::Get().puppetNoLocalKnock && puppet::LiftRule(gates::Get().knockLiftInCall) == puppet::Lift::kInCall;
				if (!knock::TakesFightKnock(hooked, npcs::IsReplica(a) || npcs::IsServerDriven(a), avatars::IsBody(a), a->IsPlayerRef()) || DrivenHere(it->first)) {
					logger::info("bodies: {:08X} the server's fight knock-down is not shown as a fall here ({}): its stagger is", it->first,
						hooked ? "not a server-run NPC's copy, or a streamed ragdoll has him" : "no knock hook in this game");
					it = g_fightKnocks.erase(it);
					continue;
				}
				k.local = a->GetFormID();
				const auto* st = a->AsActorState();
				const int   ks = st ? static_cast<int>(st->GetKnockState()) : 0;
				k.taken = k.taken || knock::Down(ks) || knock::LeadIn(ks);
				const auto  step = knock::StepFightKnock(a_now - k.at, k.word.secs, a->IsDead(), ks, k.askedAt < 0.0 ? -1.0 : a_now - k.askedAt,
					knock::ReaskAfter(gates::Get().knockReaskUntaken, k.taken, k.asks));
				if (ks != k.ks) {
					logger::info("bodies: {:08X} fight knock: engine knock state {} -> {} ({:.2f} s after the server's word)", it->first, k.ks, ks, a_now - k.at);
					k.ks = ks;
				}
				if (step == knock::FightStep::kDone) {
					logger::info("bodies: {:08X} fight knock over {:.2f} s after the server's word (knock state {}{}): the puppet has him back", it->first, a_now - k.at, ks,
						k.askedAt < 0.0 ? ", never asked" : "");
					it = g_fightKnocks.erase(it);
					continue;
				}
				if (step == knock::FightStep::kAsk) {
					AskEngineKnock(a, k.word.form);
					k.askedAt = a_now;
					++k.asks, k.taken = false;
					logger::info("bodies: {:08X} knocked down by the server's fight (push {:.1f}, down {:.1f} s): the engine's own knock-down asked for with a token force", it->first,
						k.word.push, k.word.secs);
				} else if (!(knock::Down(ks) || knock::LeadIn(ks)) && step == knock::FightStep::kHold) {
					g_frameAsked.push_back(k.local);  // (asked, not taken yet: the push still waits for the VM)
				}
				(step == knock::FightStep::kRelease ? g_frameReleased : g_frameHeld).push_back(reinterpret_cast<std::uintptr_t>(a));
				++it;
			}
		}

		constexpr double                kErrMeanLimit = 2.0, kErrMaxLimit = 10.0, kCostP95Limit = 300.0;
		constexpr double                kRotMeanLimit = 3.0, kRotMaxLimit = 15.0;  // degrees

		// The pose check's verdict line (tools/linux/gym/scenes/sim-ragdoll-knock.toml reads it).
		void Report(const Driven& a_d, std::string_view a_why)
		{
			if (a_d.errN == 0 && a_d.earlyUp == 0) {
				return;
			}
			std::vector<float> c = g_costUs;
			std::sort(c.begin(), c.end());
			const double mean = a_d.errN ? a_d.errSum / static_cast<double>(a_d.errN) : 0.0;
			const double cmean = c.empty() ? 0.0 : std::accumulate(c.begin(), c.end(), 0.0) / static_cast<double>(c.size());
			const double p95 = c.empty() ? 0.0 : c[(std::min)(c.size() - 1, c.size() * 95 / 100)];
			const double rmean = a_d.rotN ? a_d.rotSum / static_cast<double>(a_d.rotN) : 0.0;
			const bool   rotOk = rmean <= kRotMeanLimit && a_d.rotMax <= kRotMaxLimit;  // (no rotation samples: BoneWrite off, judged by position only)
			// (a body drawn at another scale than the server's: every bone is where the stream says, the lengths are not)
			const bool   scaleOk = bonewrite::ScaleOk(a_d.scaleSum, a_d.scaleN);
			const bool   poseOk = mean <= kErrMeanLimit && a_d.errMax <= kErrMaxLimit && a_d.earlyUp == 0 && a_d.judged > 0 && rotOk && scaleOk;
			const bool   costOk = p95 <= kCostP95Limit;
			logger::info("bodies: {:08X} pose check ({}): {} node samples over {} frames (judged {}, lead-in {}, engine up early {}), rendered bone vs streamed pose mean {:.2f} max {:.2f} units (limits {} / {}), rotation mean {:.2f} max {:.2f} deg over {} samples (limits {} / {}), skeleton scale stream/here {:.3f} ({:.3f}..{:.3f}) over {} bone lengths (limit 1 +- {}{}): {}; renderer cost mean {:.0f} us p95 {:.0f} us (limit {}): {}",
				a_d.form, a_why, a_d.errN, a_d.frames, a_d.judged, a_d.skipped, a_d.earlyUp, mean, a_d.errMax, kErrMeanLimit, kErrMaxLimit, rmean, a_d.rotMax, a_d.rotN, kRotMeanLimit, kRotMaxLimit,
				a_d.scaleN ? a_d.scaleSum / static_cast<double>(a_d.scaleN) : 0.0, a_d.scaleN ? a_d.scaleMin : 0.0f, a_d.scaleMax, a_d.scaleN, bonewrite::kScaleLimit, scaleOk ? "" : ", SCALE MISMATCH", poseOk ? "PASS" : "FAIL", cmean, p95, kCostP95Limit, costOk ? "PASS" : "FAIL");
			// the diagnosis: per bone, worst first. node = the verdict's error; body = the engine moved our body away from
			// where we sent it (its constraints, motors or its own get-up); map = the node is not where the engine's own
			// body puts it (the bone mapping); const = the size of the node error's mean vector in the node's frame (near
			// `node`: a constant offset; near 0 with `node` large: it varies, e.g. growing along a chain)
			std::vector<std::size_t> order;
			double                   bodySum = 0, mapSum = 0;
			std::uint64_t            n = 0;
			for (std::size_t k = 0; k < a_d.bones.size() && k < a_d.links.size(); ++k) {
				if (a_d.bones[k].n) {
					order.push_back(k);
					bodySum += a_d.bones[k].body, mapSum += a_d.bones[k].map, n += a_d.bones[k].n;
				}
			}
			std::sort(order.begin(), order.end(), [&](std::size_t x, std::size_t y) { return a_d.bones[x].node / a_d.bones[x].n > a_d.bones[y].node / a_d.bones[y].n; });
			std::string line;
			for (const auto k : order) {
				const auto&  b = a_d.bones[k];
				const double c = static_cast<double>(b.n);
				const double cv = std::sqrt(b.vec.x * b.vec.x + b.vec.y * b.vec.y + b.vec.z * b.vec.z) / c;
				line += std::format("{}{}: node {:.1f}/{:.1f} body {:.1f} map {:.1f} const {:.1f}", line.empty() ? "" : "; ", a_d.links[k].name, b.node / c, b.nodeMax, b.body / c, b.map / c, cv);
				if (b.rotN) {
					line += std::format(" rot {:.1f}/{:.1f}", b.rot / static_cast<double>(b.rotN), b.rotMax);
				}
			}
			logger::info("bodies: {:08X} per bone ({} samples; body drift mean {:.2f}, node vs its body mean {:.2f}; link-up {:.0f} us): {}", a_d.form, n,
				n ? bodySum / static_cast<double>(n) : 0.0, n ? mapSum / static_cast<double>(n) : 0.0, a_d.linkUs, line);
		}
		double                          g_nextStats = 0.0;

		bool On() { return gates::Get().serverBodies && net::Enabled(); }

		// a node's world rotation as the stream's quaternion (x, y, z, w; FromQuat's inverse)
		void ToQuat(const RE::NiMatrix3& a_m, float a_q[4])
		{
			const auto& m = a_m.entry;
			const float tr = m[0][0] + m[1][1] + m[2][2];
			float       x, y, z, w;
			if (tr > 0.0f) {
				const float r = std::sqrt(1.0f + tr) * 2.0f;
				w = 0.25f * r, x = (m[2][1] - m[1][2]) / r, y = (m[0][2] - m[2][0]) / r, z = (m[1][0] - m[0][1]) / r;
			} else if (m[0][0] > m[1][1] && m[0][0] > m[2][2]) {
				const float r = std::sqrt(1.0f + m[0][0] - m[1][1] - m[2][2]) * 2.0f;
				w = (m[2][1] - m[1][2]) / r, x = 0.25f * r, y = (m[0][1] + m[1][0]) / r, z = (m[0][2] + m[2][0]) / r;
			} else if (m[1][1] > m[2][2]) {
				const float r = std::sqrt(1.0f + m[1][1] - m[0][0] - m[2][2]) * 2.0f;
				w = (m[0][2] - m[2][0]) / r, x = (m[0][1] + m[1][0]) / r, y = 0.25f * r, z = (m[1][2] + m[2][1]) / r;
			} else {
				const float r = std::sqrt(1.0f + m[2][2] - m[0][0] - m[1][1]) * 2.0f;
				w = (m[1][0] - m[0][1]) / r, x = (m[0][2] + m[2][0]) / r, y = (m[1][2] + m[2][1]) / r, z = 0.25f * r;
			}
			const float l = std::sqrt(x * x + y * y + z * z + w * w);
			a_q[0] = x / l, a_q[1] = y / l, a_q[2] = z / l, a_q[3] = w / l;
		}

		std::string Name(std::uint32_t a_skel, std::uint32_t a_bone);

		// The sync trace (gate BodyTrace; tools/linux/gym/ragdoll_sync.py reads it): from the moment a body's stream
		// begins here until kTraceAfter seconds after its hand-back (the engine's get-up and the puppet taking him back),
		// every kTraceEvery seconds: the server tick this game shows, the knock state, the phase (W: streamed, not yet
		// drawn from it; L: drawn from the stream; U: handed back), the actor's place and heading, and every streamed bone
		// as drawn here (its 3D node by name) and as the stream has it for the same tick. Every game logs the same bones
		// keyed on the server's tick, so the report compares the games with each other and with the server at one moment.
		constexpr double kTraceEvery = 0.05, kTraceAfter = 9.0;  // (9: the human's 5.67 s clip and the puppet's take-over after it)
		struct Trace
		{
			RE::FormID                 local{};
			std::uint32_t              form{}, skel{}, nodes{};
			std::vector<std::string>   names;
			double                     next{}, until{ -1.0 };
			bool                       linked{};
		};
		std::map<std::uint32_t, Trace> g_trace;  // by entity
		// (round 27) the entities whose recovery (F_RECOVER) this game drew over the animation this frame: the trace marks them
		// drawn from the stream (ph L) like a linked knock-down, so ragdoll_sync measures a recovery's entry, middle and hand-back
		std::set<std::uint32_t> g_recoverDrawn;
		// (round 27) the local forms streaming a recovery (F_RECOVER) this frame: not Owns'. A recovering man is a standing, animated
		// actor whose place the server moves with his pelvis (phys.rs): the puppet keeps placing him (batch-1125-0738: owned, his
		// reference stayed put while the server's stepped 47 units, so the hand-back would have slid him back and then jumped him on)
		std::set<RE::FormID> g_recoverForms;

		void TraceFrame(double a_now, const std::map<std::uint32_t, SkBodyInfo>& a_live)
		{
			if (!gates::Get().bodyTrace) {
				g_trace.clear();
				return;
			}
			for (const auto& [entity, info] : a_live) {
				auto& t = g_trace[entity];
				if (t.form != info.form) {
					t = Trace{ HereId(info.form), info.form, info.skel, info.nodes };
				}
				t.until = -1.0;
				if (const auto it = g_driven.find(entity); it != g_driven.end()) {
					t.linked = !it->second.links.empty();
				}
				if ((info.flags & 4) != 0) {
					t.linked = g_recoverDrawn.contains(entity);
				}
			}
			std::vector<SkNode> nodes(64);
			for (auto it = g_trace.begin(); it != g_trace.end();) {
				auto&      t = it->second;
				const bool live = a_live.contains(it->first);
				if (!live && t.until < 0.0) {
					t.until = a_now + kTraceAfter;
				}
				if (!live && a_now > t.until) {
					it = g_trace.erase(it);
					continue;
				}
				if (a_now < t.next) {
					++it;
					continue;
				}
				t.next = a_now + kTraceEvery;
				if (t.names.empty()) {
					for (std::uint32_t k = 0; k < t.nodes && k < 64; ++k) {
						t.names.push_back(Name(t.skel, k));
					}
				}
				auto*       a = RE::TESForm::LookupByID<RE::Actor>(t.local);
				auto*       root = a && a->Is3DLoaded() ? a->Get3D() : nullptr;
				const auto* st = a ? a->AsActorState() : nullptr;
				double      rt = -1.0;
				std::uint64_t first = 0, end = 0;
				sk_body_view_ticks(g_view, it->first, a_now, &rt, &first, &end);
				const auto n = live ? sk_body_view_sample(g_view, it->first, a_now, nodes.data(), nodes.size()) : 0;
				std::string drawn, stream;
				for (std::size_t k = 0; k < t.names.size(); ++k) {
					auto* o = root && !t.names[k].empty() ? root->GetObjectByName(RE::BSFixedString(t.names[k].c_str())) : nullptr;
					drawn += o ? std::format("{}{:.1f},{:.1f},{:.1f}", k ? ";" : "", o->world.translate.x, o->world.translate.y, o->world.translate.z) : std::string(k ? ";-" : "-");
					stream += k < n ? std::format("{}{:.1f},{:.1f},{:.1f}", k ? ";" : "", nodes[k].pos[0], nodes[k].pos[1], nodes[k].pos[2]) : std::string(k ? ";-" : "-");
				}
				const char ph = live ? (t.linked ? 'L' : 'W') : 'U';
				// (round 33) our last bone write on his graph: frames ago (`wa`, -1 none; over 1: the engine posed none of his nodes since,
				// e.g. out of this game's view: the drawn nodes are stale, not drawn on this screen) and its model frame's gap from his
				// place (`fg`, units; -1 unknown)
				long long wa = -1;
				float     fgap = -1.0f;
				if (a) {
					RE::BSTSmartPointer<RE::BSAnimationGraphManager> mgr;
					if (const auto g = reinterpret_cast<std::uintptr_t>(GraphOf(a, mgr))) {
						std::scoped_lock l(g_boneLock);
						for (const auto& lw : g_lastWrites) {
							if (lw.graph == g && lw.frame > 0) {
								wa = static_cast<long long>(g_frameNo.load(std::memory_order_relaxed) - lw.frame);
								fgap = lw.gap;
							}
						}
					}
				}
				// (round 31: `r3`, the 3D root node's world z: which place the engine draws the get-up at, the actor's or its own)
				logger::info("bodies: {:08X} trace t {:.3f} rt {:.1f} first {} end {} ks {} ph {} at {:.1f},{:.1f},{:.1f} yaw {:.3f} drawn {} stream {} r3 {:.1f} wa {} fg {:.1f}", t.form, a_now, rt, first, end,
					st ? static_cast<int>(st->GetKnockState()) : -1, ph, a ? a->GetPositionX() : 0.0f, a ? a->GetPositionY() : 0.0f, a ? a->GetPositionZ() : 0.0f, a ? a->GetAngleZ() : 0.0f, drawn, stream,
					root ? root->world.translate.z : 0.0f, wa, fgap);
				++it;
			}
		}

		RE::NiMatrix3 FromQuat(const float q[4])
		{
			const float x = q[0], y = q[1], z = q[2], w = q[3];
			RE::NiMatrix3 m;
			m.entry[0][0] = 1 - 2 * (y * y + z * z), m.entry[0][1] = 2 * (x * y - z * w), m.entry[0][2] = 2 * (x * z + y * w);
			m.entry[1][0] = 2 * (x * y + z * w), m.entry[1][1] = 1 - 2 * (x * x + z * z), m.entry[1][2] = 2 * (y * z - x * w);
			m.entry[2][0] = 2 * (x * z - y * w), m.entry[2][1] = 2 * (y * z + x * w), m.entry[2][2] = 1 - 2 * (x * x + y * y);
			return m;
		}

		// a rigid body's world transform, game units (the hkMatrix3's columns are the body's axes)
		void BodyWorld(const RE::hkpRigidBody* a_rb, RE::NiMatrix3& a_rot, RE::NiPoint3& a_pos)
		{
			const auto& t = a_rb->motion.motionState.transform;
			float       c[3][4], p[4];
			_mm_storeu_ps(c[0], t.rotation.col0.quad);
			_mm_storeu_ps(c[1], t.rotation.col1.quad);
			_mm_storeu_ps(c[2], t.rotation.col2.quad);
			_mm_storeu_ps(p, t.translation.quad);
			for (int r = 0; r < 3; ++r) {
				for (int k = 0; k < 3; ++k) {
					a_rot.entry[r][k] = c[k][r];
				}
			}
			a_pos = { p[0] / kGameToHavok, p[1] / kGameToHavok, p[2] / kGameToHavok };
		}

		// The named nodes under a root, in one walk of the tree (this frame only: L1), nullptr for one not found.
		void FindNodes(RE::NiAVObject* a_o, const std::unordered_map<std::string_view, std::size_t>& a_want, std::vector<RE::NiAVObject*>& a_out, std::size_t& a_left)
		{
			if (!a_o || a_left == 0) {
				return;
			}
			if (const char* nm = a_o->name.c_str()) {
				if (const auto it = a_want.find(nm); it != a_want.end() && !a_out[it->second]) {
					a_out[it->second] = a_o;
					--a_left;
				}
			}
			if (auto* node = a_o->AsNode()) {
				for (auto& c : node->GetChildren()) {
					FindNodes(c.get(), a_want, a_out, a_left);
				}
			}
		}

		// The child indices from a_root down to a_target (false when it is not under it).
		bool PathTo(RE::NiAVObject* a_o, const RE::NiAVObject* a_target, std::vector<std::uint16_t>& a_path)
		{
			if (a_o == a_target) {
				return true;
			}
			if (auto* node = a_o ? a_o->AsNode() : nullptr) {
				auto& kids = node->GetChildren();
				for (std::uint16_t i = 0; i < kids.size(); ++i) {
					a_path.push_back(i);
					if (PathTo(kids[i].get(), a_target, a_path)) {
						return true;
					}
					a_path.pop_back();
				}
			}
			return false;
		}

		// A link's node this frame: down its path (depth steps), checked by name; nullptr if the tree changed under it.
		RE::NiAVObject* Follow(RE::NiAVObject* a_root, const Link& a_l)
		{
			auto* o = a_root;
			for (const auto i : a_l.path) {
				auto* node = o ? o->AsNode() : nullptr;
				if (!node || i >= node->GetChildren().size()) {
					return nullptr;
				}
				o = node->GetChildren()[i].get();
			}
			return o && o->name.c_str() && a_l.name == o->name.c_str() ? o : nullptr;
		}

		std::vector<RE::NiAVObject*> LinkNodes(RE::NiAVObject* a_root, const std::vector<Link>& a_links)
		{
			std::unordered_map<std::string_view, std::size_t> want;
			for (std::size_t k = 0; k < a_links.size(); ++k) {
				want.emplace(a_links[k].name, k);
			}
			std::vector<RE::NiAVObject*> out(a_links.size(), nullptr);
			std::size_t                  left = want.size();
			FindNodes(a_root, want, out, left);
			return out;
		}

		// L5: the actor's engine ragdoll, if the actor is valid in this frame and in the player's world
		RE::hkaRagdollInstance* Ragdoll(RE::Actor* a_actor, RE::bhkWorld* a_world, RE::BSTSmartPointer<RE::BSAnimationGraphManager>& a_mgr, std::uintptr_t* a_driver = nullptr, RE::BShkbAnimationGraph** a_graph = nullptr)
		{
			if (!a_actor || a_actor->IsDeleted() || a_actor->IsDisabled() || !a_actor->Is3DLoaded() || !a_actor->Get3D()) {
				return nullptr;
			}
			auto* cell = a_actor->GetParentCell();
			if (!cell || !cell->IsAttached() || cell->GetbhkWorld() != a_world) {
				return nullptr;
			}
			if (!a_actor->GetAnimationGraphManager(a_mgr) || !a_mgr) {
				return nullptr;
			}
			auto&      graphs = a_mgr->graphs;
			const auto idx = a_mgr->GetRuntimeData().activeGraph;
			if (graphs.empty() || idx >= graphs.size() || !graphs[idx]) {
				return nullptr;
			}
			auto* graph = graphs[idx].get();
			if (graph->physicsWorld && graph->physicsWorld != a_world) {
				return nullptr;
			}
			auto* driver = graph->characterInstance.ragdollDriver.get();
			auto* ragdoll = driver ? driver->ragdoll : nullptr;
			if (!ragdoll || ragdoll->rigidBodies.empty() || !ragdoll->rigidBodies[0]) {
				return nullptr;
			}
			if (a_driver) {
				*a_driver = reinterpret_cast<std::uintptr_t>(driver);
			}
			if (a_graph) {
				*a_graph = graph;
			}
			return ragdoll;
		}

		std::string Name(std::uint32_t a_skel, std::uint32_t a_bone)
		{
			char buf[128]{};
			const auto n = sk_body_view_name(g_view, a_skel, a_bone, buf, sizeof buf);
			return n ? std::string(buf) : std::string();
		}

		// Round 25 (docs/design/ragdoll.md "Round 25"; gate [Experimental] Recover): a recovering body (sk-sim recover.rs, F_RECOVER) is
		// not the engine's ragdoll. Its streamed nodes are laid over the actor's animated skeleton by bone name, through the same
		// post-animation node write as a knock-down's (BonePub, bonewrite::ApplyBlend), weighted by KnockHoldRules.h RecoverWeight of
		// the server tick shown: the engine's stagger clip (the Rock event's) at the two ends, the server's body in between.
		struct RecoverMap
		{
			std::uintptr_t            graph{};
			std::vector<int>          bone;  // per stream node: the animation skeleton's bone (-1: none)
			std::vector<std::int16_t> parents;
		};
		std::map<std::uint32_t, RecoverMap> g_recoverMaps;  // game thread, by server entity
		std::uint64_t                       g_recoverFrames = 0;
		// (round 28, KnockHoldRules.h RecoverTail) a recovery's last drawn pose, drawn on with RecoverWeight after the server's `end`
		// took its stream away (8 ticks of server time before this game shows the hand-back) until the shown tick reaches it
		struct RecoverTailPose
		{
			BonePub            pub;
			RE::FormID         local{};
			unsigned long long first{}, until{};
			double             lastTick{ -1.0 };
			bool               logged{};
		};
		std::map<std::uint32_t, RecoverTailPose> g_recoverTails;  // game thread, by server entity

		void DrawRecovery(RE::Actor* a_actor, const SkBodyInfo& a_info, double a_now, std::vector<SkNode>& a_nodes)
		{
			RE::BSTSmartPointer<RE::BSAnimationGraphManager> mgr;
			auto*       graph = GraphOf(a_actor, mgr);
			auto*       setup = graph ? graph->characterInstance.setup.get() : nullptr;
			const auto* skel = setup ? setup->animationSkeleton.get() : nullptr;
			if (!skel || skel->parentIndices.size() < skel->bones.size()) {
				return;
			}
			auto& m = g_recoverMaps[a_info.entity];
			if (m.graph != reinterpret_cast<std::uintptr_t>(graph) || m.bone.size() != a_info.nodes) {
				m = RecoverMap{ reinterpret_cast<std::uintptr_t>(graph), std::vector<int>(a_info.nodes, -1), {} };
				m.parents.assign(skel->parentIndices.begin(), skel->parentIndices.end());
				for (std::uint32_t i = 0; i < a_info.nodes; ++i) {
					const auto want = Name(a_info.skel, i);
					for (int b = 0; b < static_cast<int>(skel->bones.size()) && !want.empty(); ++b) {
						if (const char* nm = skel->bones[b].name.c_str(); nm && want == nm) {
							m.bone[i] = b;
							break;
						}
					}
				}
			}
			double             rt = -1.0;
			unsigned long long first = 0;
			sk_body_view_ticks(g_view, a_info.entity, a_now, &rt, &first, nullptr);
			const float w = gates::Get().recoverHold ? knock::RecoverWeightHeld(rt, first, sk_body_view_recover_until(g_view, a_info.entity)) : knock::RecoverWeight(rt, first, sk_body_view_recover_until(g_view, a_info.entity));
			if (w <= 0.0f) {
				return;
			}
			const auto n = sk_body_view_sample(g_view, a_info.entity, a_now, a_nodes.data(), a_nodes.size());
			BonePub    pub;
			pub.graph = m.graph;
			pub.parents = m.parents;
			pub.weight = w;
			pub.kind = 1;
			pub.place = { a_actor->GetPositionX(), a_actor->GetPositionY(), a_actor->GetPositionZ() };
			for (std::size_t i = 0; i < n && i < m.bone.size(); ++i) {
				if (m.bone[i] < 0) {
					continue;
				}
				bonewrite::Target t{};
				t.bone = m.bone[i];
				std::copy(std::begin(a_nodes[i].pos), std::end(a_nodes[i].pos), t.pos);
				std::copy(std::begin(a_nodes[i].rot), std::end(a_nodes[i].rot), t.rot);
				pub.targets.push_back(t);
			}
			std::sort(pub.targets.begin(), pub.targets.end(), [](const auto& x, const auto& y) { return x.bone < y.bone; });
			if (!pub.targets.empty()) {
				if (g_recoverFrames++ % 90 == 0) {
					logger::info("bodies: {:08X} recovering: the server's body over the animation, weight {:.2f}, {} bones (tick {:.0f}, hand-back {})", a_info.form, w, pub.targets.size(), rt,
						sk_body_view_recover_until(g_view, a_info.entity));
				}
				auto& tail = g_recoverTails[a_info.entity];
				tail = RecoverTailPose{ pub, a_actor->GetFormID(), first, sk_body_view_recover_until(g_view, a_info.entity), rt, false };
				g_frameBones.push_back(std::move(pub));
				g_recoverDrawn.insert(a_info.entity);
			}
		}

		// (round 28) the recoveries whose stream the `end` took away this game still draws, on the shown server tick, to the hand-back
		void DrawRecoveryTails(const std::map<std::uint32_t, SkBodyInfo>& a_live, double a_shownTick)
		{
			for (auto it = g_recoverTails.begin(); it != g_recoverTails.end();) {
				auto& t = it->second;
				if (a_live.contains(it->first)) {
					++it;  // (still streamed: DrawRecovery draws it and renews this)
					continue;
				}
				auto* a = RE::TESForm::LookupByID<RE::Actor>(t.local);
				RE::BSTSmartPointer<RE::BSAnimationGraphManager> mgr;
				auto*       graph = a && !a->IsDead() && gates::Get().recover && gates::Get().boneWrite ? GraphOf(a, mgr) : nullptr;
				// (round 39, RecoverHold) drawn on through the hand-back and past it, faded by the server tick (KnockHoldRules.h RecoverWeightHeld)
				const bool        held = gates::Get().recoverHold;
				const float       w = held ? knock::RecoverWeightHeld(a_shownTick, t.first, t.until) : knock::RecoverWeight(a_shownTick, t.first, t.until);
				const auto        lastTick = static_cast<unsigned long long>((std::max)(0.0, t.lastTick));
				if (!graph || reinterpret_cast<std::uintptr_t>(graph) != t.pub.graph || !(held ? knock::RecoverTailHeld(a_shownTick, lastTick, t.until) : knock::RecoverTail(a_shownTick, lastTick, t.until)) || w <= 0.0f) {
					if (held && a && a_shownTick >= static_cast<double>(t.until)) {
						bool stag = false;
						a->GetGraphVariableBool("IsStaggering", stag);
						logger::info("bodies: {:08X} recovery's held pose faded out at shown tick {:.1f} ({:.2f} s past the hand-back); the engine still staggering: {}", t.local, a_shownTick, (a_shownTick - static_cast<double>(t.until)) / 54.0, stag ? "yes" : "no");
					}
					it = g_recoverTails.erase(it);
					continue;
				}
				if (!t.logged) {
					logger::info("bodies: {:08X} recovery's stream ended at shown tick {:.1f}: its last pose drawn on to the hand-back at tick {} (weight {:.2f} now)", t.local, a_shownTick, t.until, w);
					t.logged = true;
				}
				BonePub pub = t.pub;
				pub.weight = w;
				pub.place = { a->GetPositionX(), a->GetPositionY(), a->GetPositionZ() };  // (round 33: his place this frame)
				g_frameBones.push_back(std::move(pub));
				g_recoverForms.insert(t.local);
				++it;
			}
		}

		// Map the engine's ragdoll bodies to the server's nodes by bone name, each body's frame measured in its node's.
		bool LinkUp(Driven& a_d, RE::Actor* a_actor, RE::hkaRagdollInstance* a_ragdoll, const SkBodyInfo& a_info)
		{
			auto*       root = a_actor->Get3D();
			const auto* skel = a_ragdoll->skeleton.get();
			if (!root || !skel) {
				return false;
			}
			std::map<std::string, std::uint32_t> byName;
			for (std::uint32_t k = 0; k < a_info.nodes; ++k) {
				const auto n = Name(a_info.skel, k);
				if (n.empty()) {
					++g_noNames;
					return false;  // the skeleton's names aren't here yet (`skel` comes on hello)
				}
				byName[n] = k;
			}
			a_d.links.clear();
			std::vector<Link> got;
			// every candidate's node in one walk
			std::vector<Link> cand;
			for (std::uint32_t b = 0; b < a_ragdoll->boneToRigidBodyMap.size() && b < skel->bones.size(); ++b) {
				std::string_view name = skel->bones[b].name.c_str();
				if (name.starts_with("Ragdoll_")) {
					name.remove_prefix(8);
				}
				Link l;
				l.name = std::string(name);
				cand.push_back(l);
			}
			const auto found = LinkNodes(root, cand);
			for (std::uint32_t b = 0; b < a_ragdoll->boneToRigidBodyMap.size() && b < skel->bones.size(); ++b) {
				const int i = a_ragdoll->boneToRigidBodyMap[b];
				if (i < 0 || static_cast<std::uint32_t>(i) >= a_ragdoll->rigidBodies.size() || !a_ragdoll->rigidBodies[i]) {
					continue;
				}
				std::string_view name = skel->bones[b].name.c_str();
				if (name.starts_with("Ragdoll_")) {
					name.remove_prefix(8);
				}
				const auto it = byName.find(std::string(name));
				auto*      node = found[b];
				if (it == byName.end() || !node) {
					continue;
				}
				RE::NiMatrix3 rr;
				RE::NiPoint3  rp;
				BodyWorld(a_ragdoll->rigidBodies[i], rr, rp);
				const auto&  nw = node->world;
				const auto   rt = nw.rotate.Transpose();
				const float  s = nw.scale > 0.0f ? nw.scale : 1.0f;
				Link l;
				l.rb = static_cast<std::uint32_t>(i);
				l.node = it->second;
				l.name = std::string(name);
				PathTo(root, node, l.path);
				l.rot = rt * rr;
				l.off = (rt * (rp - nw.translate)) / s;
				got.push_back(l);
			}
			if (got.empty()) {
				return false;
			}
			// taken only when this frame's offsets agree with the last frame's (bonewrite::ReadLink): a body ahead of its node (a death
			// ragdoll's push) would leave its bone off by that frame's motion for good
			float maxDelta = -1.0f;
			if (a_d.linkRead.size() == got.size()) {
				maxDelta = 0.0f;
				for (std::size_t k = 0; k < got.size(); ++k) {
					if (got[k].rb != a_d.linkRead[k].rb) {
						maxDelta = -1.0f;
						break;
					}
					maxDelta = (std::max)(maxDelta, got[k].off.GetDistance(a_d.linkRead[k].off));
				}
			}
			++a_d.linkTries;
			// (a death only: bodies held still under a knock-down are the engine's get-up cue, +0x600DF0: the engine stood him up while
			// the server still had him down, every knock after the first in review-ragdoll-knock, batch-1121-0111)
			const auto read = a_d.knocked ? bonewrite::LinkRead::kTake : bonewrite::ReadLink(maxDelta, a_d.linkTries);
			if (read == bonewrite::LinkRead::kHoldAndRead) {
				// the bodies held still for a frame, so the engine's next step leaves their nodes where they are
				const RE::hkVector4 zero(0.0f, 0.0f, 0.0f, 0.0f);
				float               fastest = 0.0f;
				for (auto* rb : a_ragdoll->rigidBodies) {
					if (rb) {
						float v[4];
						_mm_storeu_ps(v, rb->motion.linearVelocity.quad);
						fastest = (std::max)(fastest, std::sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2]) / kGameToHavok);
						rb->motion.linearVelocity = zero;
						rb->motion.angularVelocity = zero;
					}
				}
				if (a_d.linkTries <= 3) {
					logger::info("bodies: {:08X} link-up read {}: offsets moved {:.2f} units since the last frame (fastest body {:.0f} units/s): held still, read again",
						a_d.form, a_d.linkTries, maxDelta, fastest);
				}
				a_d.linkRead = std::move(got);
				return false;
			}
			logger::info("bodies: {:08X} link-up: {} links taken on read {} (offsets moved {:.2f} units since the frame before{})", a_d.form, got.size(), a_d.linkTries,
				maxDelta, read == bonewrite::LinkRead::kTakeUnsteady ? ": NOT STEADY, taken anyway" : "");
			a_d.links = std::move(got);
			a_d.linkRead.clear();
			a_d.linkTries = 0;
			return true;
		}

		// BoneWrite: each link's bone in the graph's animation skeleton (by name), and the skeleton's parent table (this
		// frame's graph, validated by Ragdoll(); copied, no pointer kept)
		void MapAnim(Driven& a_d, RE::BShkbAnimationGraph* a_graph)
		{
			a_d.parents.clear();
			a_d.shown.clear();
			for (auto& l : a_d.links) {
				l.anim = -1;
			}
			auto* setup = a_graph ? a_graph->characterInstance.setup.get() : nullptr;
			const auto* skel = setup ? setup->animationSkeleton.get() : nullptr;
			if (!skel || skel->parentIndices.size() < skel->bones.size() || skel->bones.empty()) {
				logger::info("bodies: {:08X} bone write: no animation skeleton here (the bodies alone pose it)", a_d.form);
				return;
			}
			std::unordered_map<std::string, int> byName;
			for (int b = 0; b < static_cast<int>(skel->bones.size()); ++b) {
				if (const char* n = skel->bones[b].name.c_str()) {
					byName.emplace(n, b);
				}
			}
			// (round 32) the get-up's floor contacts: the feet, then the calves (their knee joints)
			{
				const char* names[4]{ "NPC L Foot [Lft ]", "NPC R Foot [Rft ]", "NPC L Calf [LClf]", "NPC R Calf [RClf]" };
				for (std::size_t k = 0; k < 4; ++k) {
					const auto it = byName.find(names[k]);
					a_d.feet[k] = it != byName.end() ? it->second : -1;
				}
			}
			int found = 0;
			for (auto& l : a_d.links) {
				if (const auto it = byName.find(l.name); it != byName.end()) {
					l.anim = it->second;
					++found;
				}
			}
			a_d.parents.assign(skel->parentIndices.begin(), skel->parentIndices.end());
			// the scale check's bone lengths: each link's parent link (its bone's parent streamed too) and its reference local
			a_d.parentLink.assign(a_d.links.size(), -1);
			a_d.refT.assign(a_d.links.size(), std::array<float, 3>{ 0.0f, 0.0f, 0.0f });
			const auto* ref = skel->referencePose.size() >= skel->bones.size() ? reinterpret_cast<const bonewrite::Qs*>(skel->referencePose.data()) : nullptr;
			int pairs = 0;
			for (std::size_t k = 0; k < a_d.links.size(); ++k) {
				const int a = a_d.links[k].anim;
				if (a < 0 || !ref || a >= static_cast<int>(a_d.parents.size())) {
					continue;
				}
				for (std::size_t j = 0; j < a_d.links.size(); ++j) {
					if (j != k && a_d.links[j].anim >= 0 && a_d.links[j].anim == a_d.parents[a]) {
						a_d.parentLink[k] = static_cast<int>(j);
						a_d.refT[k] = { ref[a].t[0], ref[a].t[1], ref[a].t[2] };
						++pairs;
						break;
					}
				}
			}
			logger::info("bodies: {:08X} scale check: {} linked bones hang directly from a linked bone{}", a_d.form, pairs, ref ? "" : " (no reference pose: not judged)");
			logger::info("bodies: {:08X} bone write: {} of {} linked bones in the animation skeleton ({} bones)", a_d.form, found, a_d.links.size(), skel->bones.size());
		}

		// Place the engine's bodies at the server's pose and stop them: the engine's simulation of this ragdoll is overridden.
		// a linked body's pose for a streamed node pose (game units)
		void BodyFor(const Link& a_l, const SkNode& a_n, RE::NiMatrix3& a_r, RE::NiPoint3& a_p)
		{
			const auto         nr = FromQuat(a_n.rot);
			const RE::NiPoint3 np{ a_n.pos[0], a_n.pos[1], a_n.pos[2] };
			a_r = nr * a_l.rot;
			a_p = np + nr * a_l.off;
		}

		// Place the engine's bodies at the server's pose with the server's velocities (from the stream a moment earlier):
		// the engine's simulation of this ragdoll is overridden, and its own rules that read the bodies' speeds (the
		// knock-down's get-up when still, +0x600DF0) see the server's motion, not a body held still.
		void Drive(Driven& a_d, RE::hkaRagdollInstance* a_ragdoll, const std::vector<SkNode>& a_nodes, const std::vector<SkNode>& a_prev, float a_h, double a_now)
		{
			a_d.wrote.assign(a_d.links.size(), RE::NiPoint3{});
			a_d.wroteVel.assign(a_d.links.size(), RE::NiPoint3{});
			a_d.wroteAt = a_now;
			for (std::size_t k = 0; k < a_d.links.size(); ++k) {
				const auto& l = a_d.links[k];
				if (l.node >= a_nodes.size() || l.rb >= a_ragdoll->rigidBodies.size()) {
					continue;
				}
				auto* rb = a_ragdoll->rigidBodies[l.rb];
				if (!rb) {
					continue;
				}
				RE::NiMatrix3 r, r0;
				RE::NiPoint3  p, p0;
				BodyFor(l, a_nodes[l.node], r, p);
				RE::NiPoint3 v{}, w{};
				if (l.node < a_prev.size() && a_h > 0.0f) {
					BodyFor(l, a_prev[l.node], r0, p0);
					v = (p - p0) / a_h;
					// the rotation over a_h, r * r0^T, as an axis times its angle
					const auto  dr = r * r0.Transpose();
					float       dq[4];
					ToQuat(dr, dq);
					if (dq[3] < 0.0f) {
						dq[0] = -dq[0], dq[1] = -dq[1], dq[2] = -dq[2], dq[3] = -dq[3];
					}
					const float sn = std::sqrt(dq[0] * dq[0] + dq[1] * dq[1] + dq[2] * dq[2]);
					if (sn > 1e-6f) {
						const float ang = 2.0f * std::atan2(sn, dq[3]) / a_h;
						w = { dq[0] / sn * ang, dq[1] / sn * ang, dq[2] / sn * ang };
					}
				}
				a_d.wrote[k] = p, a_d.wroteVel[k] = v;
				float             q[4];
				ToQuat(r, q);
				RE::hkVector4     pos(p.x * kGameToHavok, p.y * kGameToHavok, p.z * kGameToHavok, 0.0f);
				RE::hkQuaternion  rot;
				rot.vec = RE::hkVector4(q[0], q[1], q[2], q[3]);
				// hkpMotion's virtuals have no definition in CommonLib to link against: called through the object's own
				// vtable (slot 0x0E SetPositionAndRotation, per CommonLib's hkpMotion.h). The velocity setters are plain
				// stores (slots 0x10/0x11 are `{ linearVelocity = v; }`), so the fields are written directly.
				using SetPosRot_t = void (*)(RE::hkpMotion*, const RE::hkVector4&, const RE::hkQuaternion&);
				auto** vtbl = *reinterpret_cast<void***>(&rb->motion);
				reinterpret_cast<SetPosRot_t>(vtbl[0x0E])(&rb->motion, pos, rot);
				rb->motion.linearVelocity = RE::hkVector4(v.x * kGameToHavok, v.y * kGameToHavok, v.z * kGameToHavok, 0.0f);
				rb->motion.angularVelocity = RE::hkVector4(w.x, w.y, w.z, 0.0f);
			}
		}

		void Stats(bool a_force)
		{
			const double now = Now();
			if (!a_force && now < g_nextStats) {
				return;
			}
			g_nextStats = now + 15.0;
			if (g_flinchKicks > 0) {
				logger::info("bodies: flinch: {} kicks, {} actor-frames turned, {} flinching now; bone writes {}", g_flinchKicks, g_flinchFrames, g_flinch.size(), g_boneWrites.load());
				logger::info("bodies: flinch drawn: {} frames posed by the engine, {} written, {} missed; {} not posed here", g_flinchWritten + g_flinchPosed, g_flinchWritten, g_flinchPosed,
					g_flinchUnposed);
			}
			if (g_boneWrites.load() > 0) {
				const auto sw = [](int a_site, int a_kind) { return g_siteWrites[static_cast<std::size_t>(a_site * 4 + a_kind)].load(); };
				logger::info("bodies: bone writes by site (stream/recovery/get-up blend/flinch): post-physics {}/{}/{}/{}, generated pose {}/{}/{}/{}, kept pose {}/{}/{}/{}", sw(0, 0), sw(0, 1), sw(0, 2), sw(0, 3),
					sw(1, 0), sw(1, 1), sw(1, 2), sw(1, 3), sw(2, 0), sw(2, 1), sw(2, 2), sw(2, 3));
				// (round 33, RecoverPlace) the engine's stored model frame against his place at the writes, by kind
				std::array<FrameGap, 4> fg;
				{
					std::scoped_lock l(g_boneLock);
					fg = g_frameGaps;
				}
				const auto one = [&](int k) {
					const auto& g = fg[static_cast<std::size_t>(k)];
					return std::format("{} writes, {} over 0.5 units, mean {:.1f} max {:.1f}, {} moved", g.writes, g.off, g.writes ? g.sum10 / 10.0 / g.writes : 0.0, g.max10 / 10.0, g.moved);
				};
				logger::info("bodies: model frame vs his place (RecoverPlace {}): recovery {}; get-up blend {}; flinch {}; get-up blend writes put in the frame at his place (GetUpFrame {}): {}", gates::Get().recoverPlace,
					one(1), one(2), one(3), gates::Get().getupFrame, g_frameRebuilt.load());
			}
			SkBodyStats st{};
			if (!g_view || !sk_body_view_stats(g_view, &st) || (!a_force && st.frames == 0 && st.syncs == 0)) {
				return;
			}
			logger::info("bodies: {} streamed, {} driven now; frames {}, rests {}, syncs {}, ends {}, stale {}, bad {}; driven frames {}, waiting {}, no names {}, handed back {}; engine drives skipped {}; still tests held {} released {}; bone writes {} refused {}; item frames {}, items with no reference here {}, display copies placed {} removed {}",
				sk_body_view_count(g_view), g_driven.size(), st.frames, st.rests, st.syncs, st.ends, st.stale, st.bad, g_drivenFrames, g_waiting, g_noNames, g_handBacks, g_skippedDrives.load(), g_heldTests.load(), g_releasedTests.load(), g_boneWrites.load(), g_boneRefused.load(), g_itemFrames, g_itemsUnplaced, g_displayPlaced, g_displayRemoved);
		}
	}

	namespace
	{
		// a loose item the server moves: its body's frame in its root node's, measured when first driven (game units)
		struct ItemLink
		{
			std::uint32_t form{};
			const void*   world{};
			RE::NiMatrix3 rot;
			RE::NiPoint3  off;
			bool          linked{};
		};
		std::map<std::uint32_t, ItemLink> g_items;  // by the server's entity id

		// A body whose form is a base object (a tossed or dropped item the server simulates: no reference of it exists in
		// the games) is drawn with a display copy each game places for itself: a created reference (an FF id, which the
		// sync modules leave alone), its activation blocked (only the server's own item can be taken), deleted when the
		// body leaves the stream. Kept by handle, not pointer (L1), across loads too, so a copy is never left behind.
		struct Display
		{
			RE::ObjectRefHandle handle;
			std::uint32_t       base{};
		};
		std::map<std::uint32_t, Display> g_display;  // by the server's entity id

		RE::TESObjectREFR* DisplayRef(const Display& a_d)
		{
			auto ref = a_d.handle.get();
			return ref && !ref->IsDeleted() ? ref.get() : nullptr;
		}

		void RemoveDisplay(Display& a_d)
		{
			if (auto* ref = DisplayRef(a_d)) {
				ref->Disable();
				ref->SetDelete(true);
				++g_displayRemoved;
			}
			a_d.handle.reset();
		}

		// Loose items (the server's Toss bodies and moving clutter): a placed reference here (the stream's form, mapped
		// to this game's load order) has its own Havok body placed at the server's pose every frame and its velocities
		// zeroed, as a ragdoll's bodies are. A body whose form is a base object is drawn by this game's display copy of it
		// (`Display`). Form 0 is a body only the server's sim has (a test toss): nothing to draw.
		void DriveItems(const std::map<std::uint32_t, SkBodyInfo>& a_items, RE::bhkWorld* a_world, double a_now)
		{
			std::erase_if(g_items, [&](const auto& kv) { return !a_items.contains(kv.first); });
			for (auto it = g_display.begin(); it != g_display.end();) {
				if (!a_items.contains(it->first)) {
					RemoveDisplay(it->second);
					it = g_display.erase(it);
				} else {
					++it;
				}
			}
			SkNode node{};
			auto*  player = RE::PlayerCharacter::GetSingleton();
			for (const auto& [entity, info] : a_items) {
				if (info.form == 0) {
					++g_itemsUnplaced;
					continue;
				}
				auto*              form = RE::TESForm::LookupByID(quests::ToLocal(info.form));
				RE::TESObjectREFR* ref = form ? form->AsReference() : nullptr;
				if (!ref && form && form->IsBoundObject() && player) {
					auto& dsp = g_display[entity];
					ref = DisplayRef(dsp);
					if (!ref && sk_body_view_sample(g_view, entity, a_now, &node, 1) == 1) {
						auto placed = player->PlaceObjectAtMe(static_cast<RE::TESBoundObject*>(form), false);
						if (placed) {
							placed->SetActivationBlocked(true);
							placed->extraList.SetExtraFlags(RE::ExtraFlags::Flag::kBlockActivateText, true);
							placed->SetPosition(RE::NiPoint3{ node.pos[0], node.pos[1], node.pos[2] });
							dsp = Display{ placed->GetHandle(), info.form };
							++g_displayPlaced;
							logger::info("bodies: item {} ({:08X}): a display copy placed here ({:08X})", entity, info.form, placed->GetFormID());
						}
						continue;  // (its 3D comes in a frame or two)
					}
				}
				if (!ref || ref->IsDeleted() || ref->IsDisabled() || !ref->Is3DLoaded()) {
					continue;
				}
				auto* cell = ref->GetParentCell();
				auto* root = ref->Get3D();
				if (!cell || !cell->IsAttached() || cell->GetbhkWorld() != a_world || !root) {
					continue;
				}
				auto* col = root->GetCollisionObject();
				auto* wob = col ? col->body.get() : nullptr;
				auto* brb = wob ? netimmerse_cast<RE::bhkRigidBody*>(wob) : nullptr;
				auto* rb = brb ? static_cast<RE::hkpRigidBody*>(brb->referencedObject.get()) : nullptr;
				if (!rb || sk_body_view_sample(g_view, entity, a_now, &node, 1) != 1) {
					continue;
				}
				auto& l = g_items[entity];
				if (!l.linked || l.form != info.form || l.world != static_cast<const void*>(a_world)) {
					RE::NiMatrix3 rr;
					RE::NiPoint3  rp;
					BodyWorld(rb, rr, rp);
					const auto& nw = root->world;
					const auto  rt = nw.rotate.Transpose();
					l = ItemLink{ info.form, a_world, rt * rr, (rt * (rp - nw.translate)) / (nw.scale > 0.0f ? nw.scale : 1.0f), true };
				}
				const auto         nr = FromQuat(node.rot);
				const RE::NiPoint3 np{ node.pos[0], node.pos[1], node.pos[2] };
				const auto         r = nr * l.rot;
				const auto         p = np + nr * l.off;
				float              q[4];
				ToQuat(r, q);
				RE::hkVector4    pos(p.x * kGameToHavok, p.y * kGameToHavok, p.z * kGameToHavok, 0.0f);
				RE::hkQuaternion hq;
				hq.vec = RE::hkVector4(q[0], q[1], q[2], q[3]);
				using SetPosRot_t = void (*)(RE::hkpMotion*, const RE::hkVector4&, const RE::hkQuaternion&);
				auto** vtbl = *reinterpret_cast<void***>(&rb->motion);
				reinterpret_cast<SetPosRot_t>(vtbl[0x0E])(&rb->motion, pos, hq);
				const RE::hkVector4 zero(0.0f, 0.0f, 0.0f, 0.0f);
				rb->motion.linearVelocity = zero;
				rb->motion.angularVelocity = zero;
				++g_itemFrames;
			}
		}
	}

	void OnMessage(const std::uint8_t* a_data, std::size_t a_size)
	{
		if (!gates::Get().serverBodies || !a_data) {
			return;
		}
		std::scoped_lock l(g_lock);
		if (g_inbox.size() < 4096) {
			g_inbox.emplace_back(a_data, a_data + a_size);
		}
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (a_event.ns != "shieldkin.fight" || a_event.name != "knock" || !gates::Get().fightKnock || !On()) {
			return;
		}
		knock::FightKnockWord w;
		if (!knock::ParseFightKnock(a_event.payload, w)) {
			logger::warn("bodies: a fight knock-down word this game cannot read: {}", a_event.payload.substr(0, 80));
			unresolved::Payload("fight knock", a_event.payload);
			return;
		}
		std::scoped_lock l(g_lock);
		if (g_fightKnockIn.size() < 64) {
			g_fightKnockIn.push_back(w);
		}
	}

	void ForgetOldRun()
	{
		std::scoped_lock l(g_lock);
		g_inbox.clear();  // (what was waiting came from the old run: the new run's frames come after its epoch)
		g_newRun = true;
	}

	namespace
	{
		std::atomic<std::uint32_t> g_updateThread{ 0 };  // (r907) the game thread's id, as Update saw it (OnUpdateThread)
	}

	bool KnockLiftAsked(std::uint32_t a_form)
	{
		return puppet::LiftRule(gates::Get().knockLiftInCall) == puppet::Lift::kInCall && KnockAsked(a_form);
	}

	bool OnUpdateThread()
	{
		return g_updateThread.load(std::memory_order_relaxed) == static_cast<std::uint32_t>(GetCurrentThreadId());
	}

	void Update()
	{
		g_updateThread.store(static_cast<std::uint32_t>(GetCurrentThreadId()), std::memory_order_relaxed);
		const auto t0 = SClock::now();
		struct Cost
		{
			SClock::time_point t0;
			~Cost()
			{
				// a frame that ran a one-off link-up is not a steady frame (its time is the report's `link-up`)
				if (std::exchange(g_linkFrame, false)) {
					return;
				}
				// (the sync trace is a diagnostic log, not the drive: batch-1122-0204's sim-ragdoll-knock/-kill read p95 399 us with
				// it inside, over the 300 us limit)
				const float trace = std::exchange(g_traceUs, 0.0f);
				if (!g_driven.empty() && g_costUs.size() < 100000) {
					g_costUs.push_back((std::max)(0.0f, std::chrono::duration<float, std::micro>(SClock::now() - t0).count() - trace));
				}
			}
		} cost{ t0 };
		if (!On()) {
			for (auto& [e, dsp] : g_display) {
				RemoveDisplay(dsp);
			}
			g_display.clear();
			if (g_view) {
				sk_body_view_free(g_view);
				g_view = nullptr;
				g_driven.clear();
			}
			return;
		}
		if (!g_view) {
			g_view = sk_body_view_new();
			if (!g_view) {
				return;
			}
		}
		std::deque<std::vector<std::uint8_t>> in;
		bool                                  newRun = false;
		{
			std::scoped_lock l(g_lock);
			in.swap(g_inbox);
			newRun = std::exchange(g_newRun, false);
		}
		if (newRun) {
			// The view's clock is the old run's: its ticks ran on past the new run's (which start again from 0), and the
			// view's own restart test (a frame far behind the newest tick seen) misses a new run whose ticks pass the old
			// run's last frame (a corpse at rest stops the stream): batch-1122-1707 review-ragdoll-knock, the host and
			// Bjorn showed bodies at tick 10190 on a 2468 stream (the old run's clock, 143 s on) while Freya showed 2461.
			const auto n = sk_body_view_count(g_view);
			sk_body_view_free(g_view);
			g_view = sk_body_view_new();
			logger::info("bodies: a new run of the server: the old run's body clock and {} track(s) forgotten here", n);
			if (!g_view) {
				return;
			}
		}
		const double now = Now();
		for (const auto& m : in) {
			sk_body_view_on_message(g_view, m.data(), m.size(), now);
		}
		Stats(false);
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* ui = RE::UI::GetSingleton();
		auto* cell = player ? player->GetParentCell() : nullptr;
		if (!cell || !player->Is3DLoaded() || (ui && ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME))) {
			g_driven.clear();  // a load: everything is forgotten without an engine call (L5)
			g_release.clear();
			g_fightKnocks.clear();
			g_frameDrivers.clear(), g_frameHeld.clear(), g_frameReleased.clear();
			PublishDrivers();
			return;
		}
		auto* world = cell->GetbhkWorld();
		if (!world) {
			g_driven.clear();
			g_release.clear();
			g_fightKnocks.clear();
			g_frameDrivers.clear(), g_frameHeld.clear(), g_frameReleased.clear();
			PublishDrivers();
			return;
		}
		// the bodies the stream still has
		std::map<std::uint32_t, SkBodyInfo> live, items;
		for (std::size_t i = 0, n = sk_body_view_count(g_view); i < n; ++i) {
			SkBodyInfo info{};
			if (sk_body_view_info(g_view, i, &info)) {
				(info.kind == 1 ? live : items)[info.entity] = info;
			}
		}
		DriveItems(items, world, now);
		// the hand-back hold's end: the server's get-up end on the server tick this game shows (every game the same moment), or
		// dead, or late; then the puppet takes him again (Npcs.cpp, its glide) and its restraint goes back on if we lifted it
		double shownTick = -1.0;
		sk_body_view_ticks(g_view, 0, now, &shownTick, nullptr, nullptr);
		g_shownTick = shownTick;
		for (auto it = g_restore.begin(); it != g_restore.end();) {
			auto*       a = RE::TESForm::LookupByID<RE::Actor>(it->first);
			const auto* st = a ? a->AsActorState() : nullptr;
			const int   ks = st ? static_cast<int>(st->GetKnockState()) : 0;
			const double held = now - it->second.since;
			if (!a || knock::HoldDone(a->IsDead(), shownTick, it->second.getupEnd, ks, held)) {
				if (a && !a->IsDead()) {
					if (it->second.restrain) {
						replica::RunOn(a, "SetRestrained 1");
					}
					const char* why = held >= knock::kHoldLate ? "late" : (it->second.getupEnd > 0 ? "at the server's get-up end" : "up");
					logger::info("bodies: {:08X} handed back and {} (held {:.2f} s, knock state {}, life state {}){}", a->GetFormID(), why, held, ks,
						st ? static_cast<int>(st->GetLifeState()) : -1, it->second.restrain ? ": its puppet restraint back on" : "");
					if (it->second.clipTick >= 0.0) {
						// (round 36) the clip this engine played, read from its length, against the server's (the tenet: the same on every screen)
						const bool   ended = it->second.clipEndTick >= 0.0;
						const double ran = ((ended ? it->second.clipEndTick : shownTick) - it->second.clipTick) / 54.0;
						const int    side = knock::EngineClipSide(ran, ended);
						const auto   name = [](int s) { return s == 1 ? "from his back" : (s == 0 ? "from his front" : "not known"); };
						logger::info("bodies: {:08X} get-up side: the engine's clip ran {:.2f} s{} (read as {}), the server's clip {}: {}", a->GetFormID(), ran, ended ? "" : " and still runs",
							name(side), name(it->second.side), side < 0 || it->second.side < 0 ? "not compared" : (side == it->second.side ? "the same" : "DIFFERENT"));
					}
					if (it->second.feetFrames > 0) {
						logger::info("bodies: {:08X} get-up feet: {} frames of the engine's clip held on the floor under his place (lowered {}, at most {:.1f} units)", a->GetFormID(),
							it->second.feetFrames, g_feetLowered.exchange(0), static_cast<float>(g_feetMaxDrop.exchange(0)) / 10.0f);
					}
				}
				it = g_restore.erase(it);
			} else {
				// (round 15, KnockHoldRules.h GetUpBlendWeight) the stream's last pose blended out into the engine's get-up: every
				// game the same weight on the same server tick from the `end`
				auto& h = it->second;
				if (h.clipTick >= 0.0 && h.clipEndTick < 0.0 && ks == knock::kNormal && shownTick >= 0.0) {
					h.clipEndTick = shownTick;
				}
				if (h.clipTick < 0.0 && knock::GetUpClipStarted(ks) && shownTick >= 0.0) {
					h.clipTick = shownTick;
					if (h.endTick > 0) {
						logger::info("bodies: {:08X} the engine's get-up clip began here {:.2f} s of server time after the end (knock state {}; the server's clip: {}): the last pose blended out from here",
							a->GetFormID(), (shownTick - static_cast<double>(h.endTick)) / 54.0, ks, h.side == 1 ? "from his back" : (h.side == 0 ? "from his front" : "not sent"));
					}
				}
				const double since = shownTick >= 0.0 ? knock::GetUpBlendClock(shownTick, h.clipTick) : 1e9;
				const float  w = knock::GetUpBlendWeight(since);
				// (round 32, gate GetUpFeet; BoneWriteRules.h FloorContact) through the engine's clip (knock state 6) the drawn pose is
				// held down on the floor under his place: its lowest foot or knee rests on it (round 31's trace: the feet 13-18 units up)
				const bool feet = gates::Get().getupFeet && gates::Get().boneWrite && ks == knock::kGetUp && h.feet[0] >= 0 && h.feet[1] >= 0 && !h.parents.empty() && !a->IsDead();
				const bool blend = w > 0.0f && gates::Get().linkBlend && gates::Get().boneWrite && !h.lastTargets.empty() && !a->IsDead();
				RE::BSTSmartPointer<RE::BSAnimationGraphManager> mgr;
				auto* graph = (blend || feet) ? GraphOf(a, mgr) : nullptr;
				if (graph) {
					BonePub pub;
					pub.graph = reinterpret_cast<std::uintptr_t>(graph);
					pub.parents = h.parents;
					if (blend) {
						pub.targets = h.lastTargets;
						pub.weight = w;
					}
					if (feet) {
						pub.floorZ = a->GetPositionZ();
						pub.feet = h.feet;
						++h.feetFrames;
					}
					pub.kind = 2;
					pub.place = { a->GetPositionX(), a->GetPositionY(), a->GetPositionZ() };  // (round 33: logged only)
					g_frameBones.push_back(std::move(pub));
				}
				if (!blend && !h.lastTargets.empty() && w <= 0.0f) {
					if (!h.blendLogged) {
						logger::info("bodies: {:08X} get-up blend done: the stream's last pose blended into the engine's get-up over {:.2f} s of server time (knock state {})", a->GetFormID(), knock::kGetUpBlend, ks);
						h.blendLogged = true;
					}
					h.lastTargets.clear();
				}
				++it;
			}
		}
		for (auto it = g_driven.begin(); it != g_driven.end();) {
			// (round 18) an end and the next knock arrived together: the end is still acted on, at its tick (then the new stream links as new)
			bool reknocked = false;
			if (live.contains(it->first) && it->second.knocked) {
				double        rtR = -1.0;
				std::uint64_t firstR = 0, endR = 0;
				sk_body_view_ticks(g_view, it->first, now, &rtR, &firstR, &endR);
				reknocked = knock::EndedThenReknocked(it->second.streamFirst, firstR, endR, rtR);
				if (reknocked) {
					logger::info("bodies: {:08X} the server's end at tick {} came with its next knock (first tick {}): handed back at the end's tick, then linked again", HereId(it->second.form), endR, firstR);
				}
			}
			if (!live.contains(it->first) || reknocked) {
				if (it->second.knocked || it->second.unrestrained) {
					auto& h = g_restore[HereId(it->second.form)];
					h = Hold{ now, sk_body_view_getup_end(g_view, it->first), it->second.unrestrained };
					std::uint64_t endTick = 0;
					double        rt0 = -1.0;
					sk_body_view_ticks(g_view, it->first, now, &rt0, nullptr, &endTick);
					h.endTick = endTick;
					h.side = sk_body_view_getup_side(g_view, it->first);
					if (it->second.knocked) {
						h.parents = it->second.parents;
						h.lastTargets = it->second.lastTargets;
						h.feet = it->second.feet;
						if (gates::Get().getupHold) {
							h.poseLinks = it->second.links;
							h.poseNodes = it->second.lastNodes;
						}
					}
					logger::info("bodies: {:08X} held for the engine's get-up: the server's end at tick {}, its get-up to tick {} ({:.2f} s){}", HereId(it->second.form), endTick, h.getupEnd,
						h.getupEnd > endTick && endTick > 0 ? static_cast<double>(h.getupEnd - endTick) / 54.0 : 0.0, h.lastTargets.empty() ? "" : "; the stream's last pose blended out into it");
				}
				if (it->second.knocked) {
					g_release[HereId(it->second.form)] = Release{ now, false };  // the server's word: get up now
				}
				Report(it->second, "handed back");
				++g_handBacks;  // ended (stood up) or gone: the engine has the actor back (its own get-up, the puppet's stream)
				it = g_driven.erase(it);
			} else {
				++it;
			}
		}
		g_frameDrivers.clear(), g_frameHeld.clear(), g_frameReleased.clear();
		// the knock-downs the server's `end` released: told "still" for the release window (the engine's get-up starts on
		// the server's word in every game), and the get-up's start logged against the end (the scene's check)
		for (auto it = g_release.begin(); it != g_release.end();) {
			auto*       a = RE::TESForm::LookupByID<RE::Actor>(it->first);
			const auto* st = a && a->Is3DLoaded() ? a->AsActorState() : nullptr;
			const int   ks = st ? static_cast<int>(st->GetKnockState()) : -1;
			if (st && !it->second.seen && (knock::GettingUp(ks) || ks == knock::kNormal)) {
				it->second.seen = true;
				logger::info("bodies: {:08X} the engine's get-up began {:.2f} s after the server's end (knock state {})", a->GetFormID(), now - it->second.at, ks);
			}
			if (!a || a->IsDead() || now - it->second.at > knock::kReleaseWindow) {
				if (a && !it->second.seen) {
					logger::info("bodies: {:08X} the engine had not begun its get-up {:.1f} s after the server's end (knock state {})", a->GetFormID(), knock::kReleaseWindow, ks);
				}
				it = g_release.erase(it);
				continue;
			}
			if (st && knock::Decide(false, it->second.at, now) == knock::Still::kStill) {
				g_frameReleased.push_back(reinterpret_cast<std::uintptr_t>(a));
			}
			// (round 36, GetUpHold) the engine's bodies at the server's last pose, at rest, until this game's engine starts its clip: every
			// engine chooses its get-up from the same pose (KnockHoldRules.h HoldLastPose)
			if (auto h = g_restore.find(it->first); st && h != g_restore.end() && !h->second.poseNodes.empty() && !h->second.poseLogged) {
				auto& hh = h->second;
				if (gates::Get().getupHold && knock::HoldLastPose(a->IsDead(), ks, now - hh.since)) {
					RE::BSTSmartPointer<RE::BSAnimationGraphManager> mgr;
					std::uintptr_t                                   driverAddr = 0;
					if (auto* ragdoll = Ragdoll(a, world, mgr, &driverAddr); ragdoll && driverAddr && ragdoll->rigidBodies[0]->world) {
						Driven tmp;
						tmp.links = hh.poseLinks;
						Drive(tmp, ragdoll, hh.poseNodes, hh.poseNodes, 1.0f / 54.0f, now);  // the same pose twice: velocity 0
						g_frameDrivers.push_back(driverAddr);
						++hh.poseFrames;
					}
				} else {
					hh.poseLogged = true;
					logger::info("bodies: {:08X} get-up hold: the server's last pose held on the engine's bodies for {} frames, {:.2f} s after the end, until knock state {}{}", a->GetFormID(),
						hh.poseFrames, now - hh.since, ks, now - hh.since >= knock::kPoseHoldMax ? " (the bound: the engine had not started its clip)" : "");
					hh.poseNodes.clear();
				}
			}
			++it;
		}
		FightKnocksFrame(now);
		struct Publish
		{
			~Publish() { FlinchFrame(), PublishDrivers(); }
		} publish;
		std::vector<SkNode> nodes(64), prev(64);
		g_recoverDrawn.clear();
		g_recoverForms.clear();
		DrawRecoveryTails(live, shownTick);
		for (const auto& [entity, info] : live) {
			auto* actor = spawns::ActorVia(gates::Get().regionServerMade, info.form);
			RE::BSTSmartPointer<RE::BSAnimationGraphManager> mgr;
			std::uintptr_t           driverAddr = 0;
			RE::BShkbAnimationGraph* graph = nullptr;
			auto*                    ragdoll = Ragdoll(actor, world, mgr, &driverAddr, &graph);
			auto& d = g_driven[entity];
			if (d.form != info.form || d.world != static_cast<const void*>(world)) {
				d = Driven{ info.form, world, {}, false, now, 0 };
				sk_body_view_ticks(g_view, entity, now, nullptr, &d.streamFirst, nullptr);
				// knocked down again in the last one's get-up: this stream takes him over from the hold (and its restraint
				// lifted with it: put back after this one's hand-back)
				if (auto h = g_restore.find(HereId(info.form)); h != g_restore.end()) {
					d.unrestrained = h->second.restrain;
					g_restore.erase(h);
				}
			}
			// (round 25) a recovering body: never the engine's ragdoll (no push asked, not held); its bones over his animation
			if ((info.flags & 4) != 0) {
				if (gates::Get().recover) {
					g_recoverForms.insert(HereId(info.form));
				}
				if (gates::Get().recover && gates::Get().boneWrite && actor && !actor->IsDead()) {
					DrawRecovery(actor, info, now, nodes);
				}
				continue;
			}
			if (!ragdoll) {
				continue;  // not loaded here (or another world): nothing to drive; the stream keeps its pose for when it is
			}
			// The engine must have the actor in its own ragdoll (dead, or in a knock state) for its ragdoll driver to pose the
			// bone nodes from the bodies; until then its nodes are the animation's, whatever we do to the bodies (the second
			// proof: knock state 0 throughout, node vs its body 45 units). A living actor's ragdoll bodies are in the Havok
			// world all the time in VR (keyframed to the animation), so that is no sign of it. A knocked-down actor is asked
			// with the engine's own push (PushActorAway -> KnockExplosion; a token force, the server's pose takes over).
			// (round 14) a server-scaled body keeps the server's refScale from the stream's first frame, before the ask and the link-up:
			// something on the engine's knock-down path resets it (2df78c58's gate: the actor read 1.030 at the knock's first frame)
			npcs::KeepServerScale(actor);
			const auto* as = actor ? actor->AsActorState() : nullptr;
			const int   ks = as ? static_cast<int>(as->GetKnockState()) : 0;
			const bool  dead = actor && actor->IsDead();
			// (a corpse the engine has not killed here, or the Story Guardian put back up: held down like a knock-down, its
			// body driven from the stream all the same: KnockHoldRules.h EngineRagdoll, ragdoll.md round 4 bug A)
			d.knocked = !dead;
			if (d.knocked) {
				g_frameHeld.push_back(reinterpret_cast<std::uintptr_t>(actor));  // the engine's still test: not still (KnockHoldRules.h)
				g_release.erase(actor->GetFormID());
			}
			if (as && static_cast<int>(as->GetKnockState()) != d.knock) {
				logger::info("bodies: {:08X} engine knock state {} -> {} ({:.2f} s after the stream began, frame {})", info.form, d.knock, ks, now - d.since, d.frames);
				d.knock = ks;
			}
			if (d.asked && !dead && (ks == 0 || knock::GettingUp(ks))) {
				g_frameAsked.push_back(actor->GetFormID());  // (our token knock-down runs past PuppetNoLocalKnock)
			}
			d.taken = d.taken || knock::Down(ks) || knock::LeadIn(ks);
			const auto engine = knock::EngineRagdoll(ragdoll->rigidBodies[0]->world != nullptr, dead, ks, d.askedAt < 0.0 ? -1.0 : now - d.askedAt,
				knock::ReaskAfter(gates::Get().knockReaskUntaken, d.taken, d.asks));
			if (engine != knock::Engine::kDrive) {
				++g_waiting;
				// why it waits, once per change (batch-1119-1832 melee-orgnar: a dead Orgnar's stream waited 2630 frames,
				// never driven, and nothing said whether his body was out of the world or the engine did not have him dead)
				const int why = (ragdoll->rigidBodies[0]->world ? 0 : 1) | (dead ? 2 : 0) | (ks == 0 ? 4 : 0);
				if (why != d.waitWhy) {
					logger::info("bodies: {:08X} ({}) waits: body in the world {}, dead here {}, knock state {}, life state {} ({:.2f} s after the stream began)", info.form,
						(info.flags & 2) ? "knocked down" : "dead", ragdoll->rigidBodies[0]->world ? "yes" : "no", dead ? "yes" : "no", ks,
						as ? static_cast<int>(as->GetLifeState()) : -1, now - d.since);
					d.waitWhy = why;
				}
				// (the engine's knock-down gate +0x5EB870 refuses an actor in life state 6, restrained: the NPC puppets'
				// restraint (Npcs.cpp) is lifted first, a frame before the ask; it goes back on after the hand-back)
				// (r907, [Experimental] KnockLiftInCall) the gate has one caller, KnockExplosion, and is tested once at its start; the knock
				// state is set before that call returns and the knock update (+0x686D80) tests no restraint. So the lift is the entry
				// hook's, for that call only (KnockProbe.cpp, KnockLiftAsked): the puppet stays restrained while the push waits for the
				// VM, through the fall and through the get-up, and nothing is put back at the hand-back. 0: lifted here, as before.
				if (puppet::LiftRule(gates::Get().knockLiftInCall) == puppet::Lift::kWindow && engine == knock::Engine::kAsk && !d.unrestrained && as &&
					as->GetLifeState() == RE::ACTOR_LIFE_STATE::kRestrained) {
					replica::RunOn(actor, "SetRestrained 0");
					d.unrestrained = true;
					logger::info("bodies: {:08X} knocked down on the server: its puppet restraint lifted for the engine's knock-down", info.form);
					continue;
				}
				if (engine == knock::Engine::kAsk) {
					AskEngineKnock(actor, info.form);
					logger::info("bodies: {:08X} {} on the server: the engine's ragdoll asked for (PushActorAway, a token force{})", info.form,
						(info.flags & 2) ? "knocked down" : "dead (alive here)",
						!d.asked ? "" : d.taken ? "; again: the engine had let him go" : "; again: the engine never took the last ask");
					d.asked = true;
					++d.asks, d.taken = false;
					d.askedAt = now;
				}
				continue;
			}
			if (!d.lifeLogged && (info.flags & 2) && as) {
				d.lifeLogged = true;
				// (every game must show him in the same life state: round 11's host had him in bleedout (8), the others restrained (6)).
				// Round 15: said on the first frame the engine has him down, the state its knock-down ran in. On the stream's first frame
				// it was the puppet's furniture cycle's, each game at its own point of it (sim-ragdoll-stagger on 2df78c58: Freya's
				// restraint was back on 10 s after her own seat retry, the host's and Bjorn's lifted for theirs; the restrained game lifts
				// it a frame before the ask, so every engine's knock-down runs unrestrained all the same)
				logger::info("bodies: {:08X} knocked down here in life state {}{}", info.form, static_cast<int>(as->GetLifeState()), d.unrestrained ? " (its puppet restraint lifted for it)" : "");
			}
			if (d.links.empty()) {
				const auto l0 = SClock::now();
				if (!LinkUp(d, actor, ragdoll, info)) {
					continue;
				}
				d.linkUs = std::chrono::duration<float, std::micro>(SClock::now() - l0).count();
				d.bones.assign(d.links.size(), BoneErr{});
				if (gates::Get().boneWrite) {
					MapAnim(d, graph);
				}
				g_linkFrame = true;
				// (round 17) a late link replays the stream from its first tick, so the fall is shown on this screen too
				{
					double        rt = -1.0;
					std::uint64_t first = 0;
					sk_body_view_ticks(g_view, entity, now, &rt, &first, nullptr);
					d.replayLag0 = gates::Get().linkBlend ? knock::ReplayStart(rt, first) : 0.0;
					d.linkedAt = now;
					if (d.replayLag0 > 0.0) {
						logger::info("bodies: {:08X} linked {:.2f} s of server time after the stream's first frame: its fall replayed from the first tick, caught up over {:.2f} s",
							info.form, d.replayLag0, knock::CatchUpSpan(d.replayLag0));
					}
				}
				// the entry blend: the pose this game draws now (the animation's), by stream node, to blend out of
				d.from.clear();
				d.at.clear(), d.atSet.clear();
				if (gates::Get().linkBlend) {
					if (auto* root = actor->Get3D()) {
						const auto found = LinkNodes(root, d.links);
						std::vector<SkNode> from(info.nodes);
						bool                all = true;
						for (std::size_t k = 0; k < d.links.size(); ++k) {
							const auto l = d.links[k].node;
							if (l >= from.size() || !found[k]) {
								all = false;
								break;
							}
							from[l].pos[0] = found[k]->world.translate.x, from[l].pos[1] = found[k]->world.translate.y, from[l].pos[2] = found[k]->world.translate.z;
							ToQuat(found[k]->world.rotate, from[l].rot);
						}
						if (all) {
							d.from = std::move(from);
						}
					}
				}
			}
			// (round 17) the time this body is shown at: the render time, or behind it while a late link's replay catches up
			const double lag = d.linkedAt >= 0.0 ? knock::ReplayLag(d.replayLag0, now - d.linkedAt) : 0.0;
			const double tv = now - lag;
			if (d.replayLag0 > 0.0 && lag <= 0.0) {
				logger::info("bodies: {:08X} the late link's replay caught up ({:.2f} s after the link-up): shown on the render tick from here", info.form, now - d.linkedAt);
				d.replayLag0 = 0.0;
			}
			const auto n = sk_body_view_sample(g_view, entity, tv, nodes.data(), nodes.size());
			if (n == 0) {
				continue;
			}
			constexpr float kVelH = 1.0f / 54.0f;  // one server tick: the velocities' finite difference
			const auto      n0 = sk_body_view_sample(g_view, entity, tv - kVelH, prev.data(), prev.size());
			if (!d.from.empty()) {
				// the entry blend (KnockHoldRules.h LinkWeight): weighted by the server time shown since the stream's first
				// frame, so every game is at the same weight for the same server tick; the bodies, the bone write and the
				// pose check all take the blended pose
				double        rt = -1.0;
				std::uint64_t first = 0;
				sk_body_view_ticks(g_view, entity, tv, &rt, &first, nullptr);
				const double since = rt >= 0.0 ? (rt - static_cast<double>(first)) / 54.0 : 0.0;
				const float  w = knock::LinkWeight(since), w0 = knock::LinkWeight(since - kVelH);
				if (w >= 1.0f || d.from.size() < n) {
					logger::info("bodies: {:08X} entry blend done ({:.2f} s of server time after the stream's first frame; the largest bone gap animation to stream at its start {:.1f} units)", info.form, since, d.fromGap);
					d.from.clear();
				} else {
					for (const auto& l : d.links) {
						if (l.node >= n) {
							continue;
						}
						auto&      f = d.from[l.node];
						const auto gap = std::sqrt((f.pos[0] - nodes[l.node].pos[0]) * (f.pos[0] - nodes[l.node].pos[0]) + (f.pos[1] - nodes[l.node].pos[1]) * (f.pos[1] - nodes[l.node].pos[1]) + (f.pos[2] - nodes[l.node].pos[2]) * (f.pos[2] - nodes[l.node].pos[2]));
						if (d.frames == 0) {
							d.fromGap = (std::max)(d.fromGap, gap);
						}
						if (d.at.size() < d.from.size()) {
							d.at.resize(d.from.size());
							d.atSet.assign(d.from.size(), 0);
						}
						// (round 15, OffsetBone) the gap at the blend's first frame, carried with the stream
						auto& at = d.at[l.node];
						if (!d.atSet[l.node]) {
							at = nodes[l.node];
							d.atSet[l.node] = 1;
						}
						knock::OffsetBone(f.pos, f.rot, at.pos, at.rot, nodes[l.node].pos, nodes[l.node].rot, w, nodes[l.node].pos, nodes[l.node].rot);
						if (l.node < n0) {
							knock::OffsetBone(f.pos, f.rot, at.pos, at.rot, prev[l.node].pos, prev[l.node].rot, w0, prev[l.node].pos, prev[l.node].rot);
						}
					}
				}
			}
			// the pose check: where the engine put the bone nodes (its step from our last write) against the streamed pose
			// for this frame
			const auto cls = knock::Classify(ks, dead);
			if (d.frames > 0 && cls == knock::Frame::kSkip) {
				++d.skipped;
			} else if (d.frames > 0 && cls == knock::Frame::kEarlyUp) {
				if (d.earlyUp++ == 0) {
					logger::info("bodies: {:08X} the engine got up before the server's end (knock state {}, {:.2f} s after the stream began)", info.form, ks, now - d.since);
				}
			} else if (d.frames > 0) {
				++d.judged;
			}
			if (auto* root = actor->Get3D(); root && d.frames > 0 && cls == knock::Frame::kJudge) {
				// each node down its recorded path (a few steps each); the whole tree's walk only if one moved
				std::vector<RE::NiAVObject*> nodesNow(d.links.size(), nullptr);
				bool                         lost = false;
				for (std::size_t k = 0; k < d.links.size(); ++k) {
					nodesNow[k] = Follow(root, d.links[k]);
					lost |= !nodesNow[k];
				}
				if (lost) {
					const auto found = LinkNodes(root, d.links);
					for (std::size_t k = 0; k < d.links.size(); ++k) {
						if (!nodesNow[k] && found[k]) {
							nodesNow[k] = found[k];
							d.links[k].path.clear();
							PathTo(root, found[k], d.links[k].path);
						}
					}
				}
				// the skeleton scale: each streamed bone length over its reference length drawn at this game's scale
				for (std::size_t k = 0; k < d.links.size() && k < d.parentLink.size() && k < d.refT.size(); ++k) {
					const int pk = d.parentLink[k];
					if (pk < 0 || d.links[k].node >= n || d.links[pk].node >= n) {
						continue;
					}
					const float r = bonewrite::LengthRatio(nodes[d.links[pk].node].pos, nodes[d.links[k].node].pos, d.refT[k].data(), root->world.scale);
					if (r >= 0.0f) {
						d.scaleSum += r, ++d.scaleN, d.scaleMin = (std::min)(d.scaleMin, r), d.scaleMax = (std::max)(d.scaleMax, r);
					}
				}
				for (std::size_t k = 0; k < d.links.size(); ++k) {
					const auto& l = d.links[k];
					auto*       node = nodesNow[k];
					if (!node || l.node >= n) {
						continue;
					}
					// with BoneWrite, the bone on screen was told the server's pose for its own frame (the last one): that is
					// the pose it must show; without, the engine's step from our last body write is judged against this frame's
					const RE::NiPoint3 want = k < d.shown.size() && l.anim >= 0 ? d.shown[k] : RE::NiPoint3{ nodes[l.node].pos[0], nodes[l.node].pos[1], nodes[l.node].pos[2] };
					const auto         diff = node->world.translate - want;
					const double       e = diff.Length();
					d.errSum += e, d.errMax = (std::max)(d.errMax, e), ++d.errN;
					auto& b = d.bones[k];
					b.node += e, b.nodeMax = (std::max)(b.nodeMax, e), ++b.n;
					b.vec += node->world.rotate.Transpose() * diff;
					if (k < d.shownRot.size() && l.anim >= 0) {
						// the rotation BoneWrite gave it (the position check alone passes a bone turned the wrong way)
						bonewrite::M3 have, told;
						for (int i = 0; i < 3; ++i) {
							for (int j = 0; j < 3; ++j) {
								have.m[i][j] = node->world.rotate.entry[i][j];
								told.m[i][j] = d.shownRot[k].entry[i][j];
							}
						}
						float norm = 0.0f;  // a bone not told this frame (left zero) is not judged
						for (int i = 0; i < 3; ++i) {
							for (int j = 0; j < 3; ++j) {
								norm += told.m[i][j] * told.m[i][j];
							}
						}
						const double a = norm > 1.5f ? bonewrite::AngleDeg(have, told) : -1.0;
						if (a >= 0.0) {
							d.rotSum += a, d.rotMax = (std::max)(d.rotMax, a), ++d.rotN;
							b.rot += a, b.rotMax = (std::max)(b.rotMax, a), ++b.rotN;
						}
					}
					if (l.rb < ragdoll->rigidBodies.size() && ragdoll->rigidBodies[l.rb]) {
						RE::NiMatrix3 rr;
						RE::NiPoint3  rp;
						BodyWorld(ragdoll->rigidBodies[l.rb], rr, rp);
						if (k < d.wrote.size()) {
							b.body += rp.GetDistance(d.wrote[k] + d.wroteVel[k] * static_cast<float>(now - d.wroteAt));
						}
						// the node the engine's body implies: body = node * link, so node = body * link^-1
						const auto nr = rr * l.rot.Transpose();
						b.map += node->world.translate.GetDistance(rp - nr * l.off);
					}
				}
			}
			d.lastNodes.assign(nodes.begin(), nodes.begin() + n);
			Drive(d, ragdoll, d.lastNodes, std::vector<SkNode>(prev.begin(), prev.begin() + n0), kVelH, now);
			g_frameDrivers.push_back(driverAddr);
			if (gates::Get().boneWrite && !d.parents.empty() && graph) {
				BonePub pub;
				pub.graph = reinterpret_cast<std::uintptr_t>(graph);
				pub.parents = d.parents;
				d.shown.assign(d.links.size(), RE::NiPoint3{});
				d.shownRot.assign(d.links.size(), RE::NiMatrix3{});
				for (std::size_t k = 0; k < d.links.size(); ++k) {
					const auto& l = d.links[k];
					if (l.anim < 0 || l.node >= n) {
						continue;
					}
					bonewrite::Target t{};
					t.bone = l.anim;
					std::copy(std::begin(nodes[l.node].pos), std::end(nodes[l.node].pos), t.pos);
					std::copy(std::begin(nodes[l.node].rot), std::end(nodes[l.node].rot), t.rot);
					pub.targets.push_back(t);
					d.shown[k] = RE::NiPoint3{ t.pos[0], t.pos[1], t.pos[2] };
					d.shownRot[k] = FromQuat(t.rot);
				}
				std::sort(pub.targets.begin(), pub.targets.end(), [](const auto& x, const auto& y) { return x.bone < y.bone; });
				d.lastTargets = pub.targets;
				g_frameBones.push_back(std::move(pub));
			}
			if (now >= d.nextReport) {
				if (d.nextReport > 0.0) {
					Report(d, "every 10 s");
				}
				d.nextReport = now + 10.0;
			}
			if (d.frames++ == 0) {
				logger::info("bodies: {:08X} ({}): the server's ragdoll drives it here ({} of {} bodies linked)", info.form, (info.flags & 2) ? "knocked down" : "dead", d.links.size(), ragdoll->rigidBodies.size());
				// BoneWrite solves the streamed bones against the graph's worldFromModel; the nodes hang from the 3D root. On a
				// scaled actor the two must agree, or every bone is off by the difference (sim-ragdoll-knock-scaled)
				if (const auto* root = actor->Get3D(); root && graph) {
					const auto* wfm = *reinterpret_cast<const bonewrite::Qs* const*>(reinterpret_cast<std::uintptr_t>(graph) + 0x148);
					// the engine's own mass for each body of this actor's ragdoll (1 / inertiaAndMassInv.w), summed: on a scaled actor this
					// reads whether the engine scales the ragdoll's mass with the actor (the server's ragdoll must do the same)
					// (batch-1120-1324 read 0.00 kg: a keyframed body's inverse mass is 0. Havok keeps the dynamic motion it replaced
					// in hkpMotion::savedMotion (+0x128, CommonLib's layout): its mass is the ragdoll's own, read in this frame only)
					float massSum = 0.0f;
					int   live = 0, saved = 0, none = 0;
					for (const auto& rbp : ragdoll->rigidBodies) {
						if (rbp) {
							float mi[4];
							_mm_storeu_ps(mi, rbp->motion.inertiaAndMassInv.quad);
							if (mi[3] > 0.0f) {
								massSum += 1.0f / mi[3], ++live;
							} else if (const auto* sm = reinterpret_cast<const RE::hkpMotion*>(rbp->motion.savedMotion); sm) {
								_mm_storeu_ps(mi, sm->inertiaAndMassInv.quad);
								if (mi[3] > 0.0f && std::isfinite(mi[3])) {
									massSum += 1.0f / mi[3], ++saved;
								} else {
									++none;
								}
							} else {
								++none;
							}
						}
					}
					logger::info("bodies: {:08X} scale: actor {:.3f}, 3D root {:.3f}, worldFromModel {}; the engine's ragdoll mass {:.2f} kg over {} bodies (dynamic {}, from the saved motion {}, unread {}; motion type {})", info.form, actor->GetScale(), root->world.scale,
						wfm ? std::format("{:.3f} at ({:.0f}, {:.0f}, {:.0f}) vs root ({:.0f}, {:.0f}, {:.0f})", wfm->s[0], wfm->t[0], wfm->t[1], wfm->t[2], root->world.translate.x, root->world.translate.y, root->world.translate.z) : std::string("none"),
						massSum, ragdoll->rigidBodies.size(), live, saved, none,
						!ragdoll->rigidBodies.empty() && ragdoll->rigidBodies[0] ? static_cast<int>(ragdoll->rigidBodies[0]->motion.type.underlying()) : -1);
				}
			}
			++g_drivenFrames;
		}
		const auto tt = SClock::now();
		TraceFrame(now, live);
		g_traceUs += std::chrono::duration<float, std::micro>(SClock::now() - tt).count();
	}

	bool Driving(std::uintptr_t a_driver)
	{
		if (!a_driver) {
			return false;
		}
		for (auto& d : g_drivers) {
			if (d.load(std::memory_order_relaxed) == a_driver) {
				return true;
			}
		}
		return false;
	}

	bool Owns(RE::FormID a_form)
	{
		a_form = OwnId(a_form);
		if (g_recoverForms.contains(a_form)) {
			return false;  // (round 27) recovering: standing, animated, placed by the puppet on the server's path
		}
		if (std::ranges::any_of(g_fightKnocks, [&](const auto& x) { return x.second.local == a_form && x.second.askedAt >= 0.0; })) {
			return true;  // (r979: the engine has him down on the server's word)
		}
		if (g_restore.contains(a_form)) {
			return true;
		}
		for (const auto& [e, d] : g_driven) {
			if (HereId(d.form) == a_form) {
				return true;
			}
		}
		return false;
	}

	bool GetUpWarp(RE::FormID a_form, float* a_w)
	{
		a_form = OwnId(a_form);
		const auto it = g_restore.find(a_form);
		if (it == g_restore.end() || it->second.getupEnd == 0 || it->second.endTick == 0 || it->second.getupEnd <= it->second.endTick) {
			return false;
		}
		if (a_w) {
			*a_w = knock::WarpWeight(g_shownTick, it->second.endTick, it->second.getupEnd);
		}
		return true;
	}

	void CountSkippedDrive() { g_skippedDrives.fetch_add(1, std::memory_order_relaxed); }

	namespace
	{
		// (r1177) as Update drives a corpse of the server's: this frame, this world, its ragdoll in the world and moved by the engine's own simulation
		RE::hkaRagdollInstance* CorpseRagdoll(RE::Actor* a_actor, RE::BSTSmartPointer<RE::BSAnimationGraphManager>& a_mgr)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* cell = player && player->Is3DLoaded() ? player->GetParentCell() : nullptr;
			auto* world = cell ? cell->GetbhkWorld() : nullptr;
			if (!world || !a_actor || !a_actor->IsDead() || Owns(a_actor->GetFormID())) {
				return nullptr;
			}
			auto* ragdoll = Ragdoll(a_actor, world, a_mgr);
			if (!ragdoll || !ragdoll->rigidBodies[0]->world || ragdoll->rigidBodies[0]->motion.type.get() == RE::hkpMotion::MotionType::kKeyframed) {
				return nullptr;
			}
			return ragdoll;
		}
	}

	bool CorpseRoot(RE::Actor* a_actor, float (&a_at)[3], float (&a_vel)[3])
	{
		RE::BSTSmartPointer<RE::BSAnimationGraphManager> mgr;
		auto*                                            ragdoll = CorpseRagdoll(a_actor, mgr);
		if (!ragdoll) {
			return false;
		}
		const auto* rb = ragdoll->rigidBodies[0];
		float       p[4], v[4];
		_mm_storeu_ps(p, rb->motion.motionState.transform.translation.quad);
		_mm_storeu_ps(v, rb->motion.linearVelocity.quad);
		for (int k = 0; k < 3; ++k) {
			a_at[k] = p[k] / kGameToHavok, a_vel[k] = v[k] / kGameToHavok;
		}
		return true;
	}

	bool CorpseShift(RE::Actor* a_actor, const float (&a_shift)[3], const float (&a_dv)[3], bool a_stop)
	{
		RE::BSTSmartPointer<RE::BSAnimationGraphManager> mgr;
		auto*                                            ragdoll = CorpseRagdoll(a_actor, mgr);
		if (!ragdoll) {
			return false;
		}
		const bool moves = a_shift[0] != 0.0f || a_shift[1] != 0.0f || a_shift[2] != 0.0f;
		// (hkpEntity::activate, as Brawl.cpp's hit does: a body that sleeps would not be simulated from its new place)
		static const REL::Relocation<void (*)(RE::hkpEntity*)> activate{ RELOCATION_ID(60096, 60849) };
		activate(ragdoll->rigidBodies[0]);
		for (std::int32_t i = 0; i < static_cast<std::int32_t>(ragdoll->rigidBodies.size()); ++i) {
			auto* rb = ragdoll->rigidBodies[i];
			if (!rb) {
				continue;
			}
			if (moves) {
				RE::NiMatrix3 r;
				RE::NiPoint3  at;
				BodyWorld(rb, r, at);
				float q[4];
				ToQuat(r, q);
				const RE::hkVector4 pos((at.x + a_shift[0]) * kGameToHavok, (at.y + a_shift[1]) * kGameToHavok, (at.z + a_shift[2]) * kGameToHavok, 0.0f);
				RE::hkQuaternion    rot;
				rot.vec = RE::hkVector4(q[0], q[1], q[2], q[3]);
				using SetPosRot_t = void (*)(RE::hkpMotion*, const RE::hkVector4&, const RE::hkQuaternion&);  // (Drive's own write, above)
				auto** vtbl = *reinterpret_cast<void***>(&rb->motion);
				reinterpret_cast<SetPosRot_t>(vtbl[0x0E])(&rb->motion, pos, rot);
			}
			if (a_stop) {
				rb->motion.linearVelocity = RE::hkVector4(0.0f, 0.0f, 0.0f, 0.0f);
				rb->motion.angularVelocity = RE::hkVector4(0.0f, 0.0f, 0.0f, 0.0f);
			} else {
				float v[4];
				_mm_storeu_ps(v, rb->motion.linearVelocity.quad);
				rb->motion.linearVelocity = RE::hkVector4(v[0] + a_dv[0] * kGameToHavok, v[1] + a_dv[1] * kGameToHavok, v[2] + a_dv[2] * kGameToHavok, 0.0f);
			}
		}
		return true;
	}

	void KillHere(RE::Actor* a_actor, const char* a_why)
	{
		if (!a_actor || a_actor->IsDead()) {
			return;
		}
		// once a second at most: an actor the engine will not kill (an essential one goes to bleedout, a restrained one stays
		// as it is) was killed again every frame, 1350 times in a minute (batch-1122-0204 review-ragdoll-kill, Bjorn's and
		// Freya's Orgnar), each one asking for the engine's death ragdoll again under the server's stream
		// Round 4: backing off (1, 2, 4, 8, 16, then 30 s; KnockHoldRules.h KillRetryAfter): the server's body no longer waits
		// for the engine's death here (EngineRagdoll: a corpse alive here gets the token knock-down), so a re-kill draws
		// nothing; it only keeps trying to make the engine's own state agree
		struct Tried
		{
			double at{};
			int    n{};
		};
		static std::map<RE::FormID, Tried> tried;
		const double now = std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count();
		auto&        t = tried[a_actor->GetFormID()];
		if (t.n > 0 && now - t.at >= knock::kKillForget) {
			t.n = 0;
		}
		if (t.n > 0 && now - t.at < knock::KillRetryAfter(t.n)) {
			return;
		}
		if (t.n > 0) {
			logger::info("bodies: {:08X} still not dead here {:.1f} s after the last kill (life state {}; try {}): killed again", a_actor->GetFormID(), now - t.at,
				a_actor->AsActorState() ? static_cast<int>(a_actor->AsActorState()->GetLifeState()) : -1, t.n + 1);
		}
		t.at = now;
		++t.n;
		if (gates::Get().deathRagdoll && gates::Get().serverBodies) {
			a_actor->KillImpl(nullptr, 0.0f, true, true);
			logger::info("bodies: {:08X} killed here by the engine's own kill, its ragdoll instant ({}; DeathRagdoll)", a_actor->GetFormID(), a_why);
		} else {
			a_actor->KillImmediate();
		}
	}

	bool WantsBones(std::uintptr_t a_graph)
	{
		if (!a_graph) {
			return false;
		}
		for (auto& g : g_boneGraphs) {
			if (g.load(std::memory_order_relaxed) == a_graph) {
				return true;
			}
		}
		return false;
	}

	int WriteBones(std::uintptr_t a_graph, void* a_pose, std::uint32_t a_count, const void* a_worldFromModel, int a_site)
	{
		if (!a_pose || !a_worldFromModel || a_count == 0) {
			return 0;
		}
		std::scoped_lock l(g_boneLock);
		// every publication for this graph, in order (animwrite-2: a flinch published after a get-up blend's for the same actor was
		// never applied: only the first match was). The targets stay the first publication's, as before; later turns go on top
		int  total = 0;
		bool targeted = false;
		for (auto& b : g_bones) {
			if (b.graph != a_graph) {
				continue;
			}
			b.posed = true;
			// the pose must be this skeleton's (a graph freed and another made at its address this frame: its own pose)
			if (a_count > b.parents.size()) {
				g_boneRefused.fetch_add(1, std::memory_order_relaxed);
				return total;
			}
			const bool target = !b.targets.empty() && !targeted;
			targeted = targeted || target;
			// (round 33, RecoverPlace) the stored frame against his place now: logged for every kind; a recovery's targets are put
			// in the frame at his place when the gate is on (BoneWriteRules.h AtPlace)
			const auto& stored = *static_cast<const bonewrite::Qs*>(a_worldFromModel);
			bonewrite::Qs frame = stored;
			float         gap = -1.0f;
			const auto    nowFrame = g_frameNo.load(std::memory_order_relaxed);
			LastWrite*    slot = nullptr;
			for (auto& lw : g_lastWrites) {
				if (lw.graph == a_graph) {
					slot = &lw;
					break;
				}
				if (!slot || lw.frame < slot->frame) {
					slot = &lw;  // (else the oldest)
				}
			}
			if (slot->graph != a_graph) {
				*slot = LastWrite{ a_graph };
			}
			if (std::isfinite(b.place[0])) {
				const bool move = b.kind == 1 && gates::Get().recoverPlace;
				if (b.kind == 2 && gates::Get().getupFrame) {
					// (round 40) the get-up clip's first frame: its stored frame is the clip's own start, turned and shifted from
					// where the root is drawn; the frame at his place with the last good rotation (a good frame within 0.5 s)
					bool rebuilt = false;
					frame = bonewrite::AtDrawFrame(stored, b.place.data(), slot->good, slot->goodFrame > 0 && nowFrame - slot->goodFrame <= 45, 2.0f, &gap, &rebuilt);
					if (rebuilt) {
						g_frameRebuilt.fetch_add(1, std::memory_order_relaxed);
					}
				} else {
					frame = bonewrite::AtPlace(stored, b.place.data(), move ? 0.5f : 1e30f, &gap);
				}
				if (gap >= 0.0f && gap <= 2.0f) {
					slot->good = stored;
					slot->goodFrame = nowFrame;
				}
				auto& fg = g_frameGaps[b.kind & 3];
				++fg.writes;
				const auto g10 = static_cast<std::uint64_t>(gap * 10.0f);
				fg.sum10 += g10;
				fg.max10 = (std::max)(fg.max10, g10);
				fg.off += gap > 0.5f ? 1 : 0;
				fg.moved += move && gap > 0.5f ? 1 : 0;
			}
			slot->frame = nowFrame, slot->gap = gap, slot->site = a_site;
			int wrote = !target ? 0 : bonewrite::ApplyBlend(static_cast<bonewrite::Qs*>(a_pose), static_cast<int>(a_count), b.parents.data(), static_cast<int>(b.parents.size()),
				frame, b.targets.data(), static_cast<int>(b.targets.size()), b.weight);
			if (!b.turns.empty()) {  // (Flinch: the struck bones turned after the server's pose, if any)
				wrote += flinch::ApplyTurns(static_cast<bonewrite::Qs*>(a_pose), static_cast<int>(a_count), b.parents.data(), static_cast<int>(b.parents.size()),
					*static_cast<const bonewrite::Qs*>(a_worldFromModel), b.turns);
			}
			if (std::isfinite(b.floorZ)) {  // (round 32, GetUpFeet: the get-up's lowest foot or knee on the floor, after the blend)
				const float dz = bonewrite::FloorContact(static_cast<bonewrite::Qs*>(a_pose), static_cast<int>(a_count), b.parents.data(), static_cast<int>(b.parents.size()),
					*static_cast<const bonewrite::Qs*>(a_worldFromModel), b.feet.data(), knock::kFeetRest, 4, b.floorZ, knock::kFeetTol, knock::kFeetMaxDrop);
				if (dz < 0.0f) {
					++wrote;
					g_feetLowered.fetch_add(1, std::memory_order_relaxed);
					const auto d10 = static_cast<std::uint64_t>(-dz * 10.0f);
					for (auto m = g_feetMaxDrop.load(std::memory_order_relaxed); d10 > m && !g_feetMaxDrop.compare_exchange_weak(m, d10, std::memory_order_relaxed);) {
					}
				}
			}
			if (wrote > 0) {
				b.wrote = true;
				g_boneWrites.fetch_add(1, std::memory_order_relaxed);
				if (a_site >= 0 && a_site < 3) {
					g_siteWrites[static_cast<std::size_t>(a_site * 4 + (b.kind & 3))].fetch_add(1, std::memory_order_relaxed);
				}
			}
			total += wrote;
		}
		return total;
	}

	namespace
	{
		std::map<std::uint32_t, double> g_staggerShown;  // game thread: when the server's stagger (12) last played on a form
	}

	void StaggerShown(std::uint32_t a_form)
	{
		g_staggerShown[a_form] = Now();
	}

	void Rock(RE::Actor* a_target, float a_bearing, float a_pointDv, float a_step, float a_secs)
	{
		if (!a_target || !gates::Get().rock || a_target->IsDead() || a_target == RE::PlayerCharacter::GetSingleton()) {
			return;
		}
		const float deg = flinch::RockPeakDeg(a_pointDv);
		if (deg > 0.0f) {
			std::scoped_lock l(g_flinchLock);
			if (g_flinchHits.size() < 64) {
				g_flinchHits.push_back({ a_target->GetHandle(), a_target->GetHandle(), 0, false, -1, deg, a_bearing });
			}
		}
		const float mag = flinch::StaggerMagnitude(a_step);
		const auto  form = a_target->GetFormID();
		const auto  it = g_staggerShown.find(form);
		const bool  shown = it != g_staggerShown.end() && Now() - it->second < 0.5;
		if (mag > 0.0f && !shown && !DrivenHere(form)) {
			a_target->SetGraphVariableFloat("staggerMagnitude", mag);
			a_target->SetGraphVariableFloat("staggerDirection", flinch::StaggerDirection(a_bearing, a_target->GetAngleZ()));
			a_target->NotifyAnimationGraph("staggerStart");
		}
		static std::uint64_t logged = 0;
		if (logged++ < 60) {
			logger::info("bodies: {:08X} rock {:.2f} m/s at heading {:.2f} rad: flinch {:.1f} deg, step {:.2f} m over {:.2f} s{}", form, a_pointDv, a_bearing, deg, a_step, a_secs,
				mag > 0.0f ? (shown ? " (the server's stagger already played)" : ", stagger clip") : "");
		}
	}

	bool KnockAsked(std::uint32_t a_form)
	{
		if (!a_form) {
			return false;
		}
		for (auto& f : g_asked) {
			if (f.load(std::memory_order_relaxed) == a_form) {
				return true;
			}
		}
		return false;
	}

	int StillFor(std::uintptr_t a_actor)
	{
		if (!a_actor) {
			return 0;
		}
		for (auto& h : g_held) {
			if (h.load(std::memory_order_relaxed) == a_actor) {
				g_heldTests.fetch_add(1, std::memory_order_relaxed);
				return 1;
			}
		}
		for (auto& r : g_released) {
			if (r.load(std::memory_order_relaxed) == a_actor) {
				g_releasedTests.fetch_add(1, std::memory_order_relaxed);
				return 2;
			}
		}
		return 0;
	}

	bool Command(const std::string& a_cmd)
	{
		if (a_cmd.rfind("!bodies", 0) != 0) {
			return false;
		}
		Stats(true);
		return true;
	}
}
