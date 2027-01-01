#pragma once
// View-side helpers shared by every replica (remote players and authority-owned NPCs), so both
// look and move identically (docs/design/npc-authority.md, "One replica pipeline").

#include "sk/net/Interp.h"

#include "Gates.h"
#include "FormFactory.h"
#include "Locomotion.h"
#include "PuppetRules.h"
#include "Tune.h"

#include <atomic>
#include <mutex>
#include <unordered_map>
#include <utility>

namespace shieldkin::replica
{
	// The space an actor is in: its worldspace (exterior) or its cell (interior). Interiors reuse
	// coordinates, so positions only mean something together with this.
	inline std::uint32_t SpaceOf(RE::TESObjectREFR* a_ref)
	{
		if (!a_ref) {
			return 0;
		}
		if (auto* ws = a_ref->GetWorldspace()) {
			return ws->GetFormID();
		}
		auto* cell = a_ref->GetParentCell();
		return cell ? cell->GetFormID() : 0;
	}

	// Runs a console command with a_ref as the selected reference (engine-native state changes,
	// e.g. SetRestrained, for which CommonLib has no direct call).
	inline void RunOn(RE::TESObjectREFR* a_ref, std::string_view a_cmd)
	{
		auto* factory = shieldkin::FormFactoryByType(RE::FormType::Script);
		auto* script = factory ? static_cast<RE::Script*>(factory->Create()) : nullptr;
		if (!script) {
			logger::error("replica: cannot create script for '{}'", a_cmd);
			return;
		}
		script->SetCommand(a_cmd);
		script->CompileAndRun(a_ref);
		delete script;
	}

	constexpr RE::FormID kDoNothing = 0x000654E2;  // vanilla DoNothing: a replica's package

	// SetRestrained 1 on a replica, except ([Experimental] DeadStayDead) on a dying or dead actor: the engine's restraint sets life state 6
	// whatever it was and stands a corpse up alive (PuppetRules.h RestrainKeepsLife; mq-run round 69, the Giant 000C97D2). Whether it ran.
	inline bool Restrain(RE::Actor* a_actor, const char* a_why)
	{
		if (gates::Get().deadStayDead) {
			const auto* st = a_actor->AsActorState();
			const int   life = st ? static_cast<int>(st->GetLifeState()) : puppet::kLifeAlive;
			if (!puppet::RestrainKeepsLife(life)) {
				static std::atomic<std::uint32_t> s_logged{ 0 };
				if (s_logged.fetch_add(1, std::memory_order_relaxed) < 64) {
					logger::info("replica: {} ({:08X}) not restrained ({}): life state {}, dying or dead (DeadStayDead: the restraint would stand it up alive)",
						a_actor->GetName(), a_actor->GetFormID(), a_why, life);
				}
				return false;
			}
		}
		RunOn(a_actor, "SetRestrained 1");
		return true;
	}

	// Local AI must not make decisions for a replica (sit in chairs, wander, sandbox): restrain it and
	// give it vanilla DoNothing (000654E2). It still breathes, blinks and head-tracks.
	inline void Silence(RE::Actor* a_actor, bool a_restrain = true)
	{
		if (a_restrain) {
			Restrain(a_actor, "silenced");
		}
		if (auto* pkg = RE::TESForm::LookupByID<RE::TESPackage>(kDoNothing)) {
			a_actor->PutCreatedPackage(pkg, true, false, false);
		}
	}

	// (mq-run round 82, [Experimental] StoryRestraint) the story's last SetRestrained per actor (Quests.cpp applies the server's command
	// and notes it here): our own unrestraints never undo it (PuppetRules.h MayUnrestrain).
	inline std::unordered_map<RE::FormID, puppet::StoryRestraint>& StoryRestraints()
	{
		static std::unordered_map<RE::FormID, puppet::StoryRestraint> s;
		return s;
	}
	inline std::mutex& StoryRestraintsLock()
	{
		static std::mutex m;
		return m;
	}
	inline void NoteStoryRestraint(RE::FormID a_actor, bool a_arg, bool a_hasArg)
	{
		std::scoped_lock l(StoryRestraintsLock());
		StoryRestraints()[a_actor] = puppet::StoryRestraintAfter(a_arg, a_hasArg);
	}
	// (r904, [Experimental] AwayNoAi) the story's last EnableAI per actor (Quests.cpp notes the server's command): true where the story
	// switched its AI off. Npcs.cpp HoldAi never switches such an actor's AI on again (PuppetRules.h AiRule's a_ours).
	inline std::unordered_map<RE::FormID, bool>& StoryAiOff()
	{
		static std::unordered_map<RE::FormID, bool> s;
		return s;
	}
	inline void NoteStoryAi(RE::FormID a_actor, bool a_on)
	{
		std::scoped_lock l(StoryRestraintsLock());
		StoryAiOff()[a_actor] = !a_on;
	}
	inline bool StoryKeepsAiOff(RE::FormID a_actor)
	{
		std::scoped_lock l(StoryRestraintsLock());
		const auto       it = StoryAiOff().find(a_actor);
		return it != StoryAiOff().end() && it->second;
	}
	// `SetRestrained 0` for our own reasons (a replica released, a seat's or a fight's moment), unless the story holds the restraint.
	inline bool Unrestrain(RE::Actor* a_actor, const char* a_why)
	{
		auto story = puppet::StoryRestraint::kNone;
		{
			std::scoped_lock l(StoryRestraintsLock());
			if (auto it = StoryRestraints().find(a_actor->GetFormID()); it != StoryRestraints().end()) {
				story = it->second;
			}
		}
		if (!puppet::MayUnrestrain(gates::Get().storyRestraint, story)) {
			static std::atomic<std::uint32_t> s_logged{ 0 };
			if (s_logged.fetch_add(1, std::memory_order_relaxed) < 64) {
				logger::info("replica: {} ({:08X}) kept restrained ({}): the story restrained it (StoryRestraint)", a_actor->GetName(), a_actor->GetFormID(), a_why);
			}
			return false;
		}
		RunOn(a_actor, "SetRestrained 0");
		return true;
	}

	// (r907, [Experimental] FightLiftInCall / SeatLiftInCall; PuppetRules.h LiftRule) A server command's engine call on a restrained puppet:
	// the restraint is off for the call only. Made before the call, destroyed when it returns, on the game thread: no frame of this game's
	// engine sees the copy unrestrained. The life-state bits are written directly (Actor::SetRestrained is SetLifeState(6) plus a stop of
	// the mover, and SetLifeState 6 <-> 0 only marks the change and writes the bits: +0x5EB970, +0x5F6600); the story's own restraint is
	// never lifted (MayUnrestrain), and a call that left the copy dying or dead leaves it so (LifeAfterCall).
	// (r962) the actor whose restraint is off for an engine call under way on this thread: still the server's for the mind guards
	inline const RE::Actor*& LiftedInCall()
	{
		static thread_local const RE::Actor* s_actor = nullptr;
		return s_actor;
	}

	class InCallLift
	{
	public:
		InCallLift(RE::Actor* a_actor, const char* a_why)
		{
			auto* st = a_actor ? a_actor->AsActorState() : nullptr;
			if (!st) {
				return;
			}
			auto story = puppet::StoryRestraint::kNone;
			{
				std::scoped_lock l(StoryRestraintsLock());
				if (auto it = StoryRestraints().find(a_actor->GetFormID()); it != StoryRestraints().end()) {
					story = it->second;
				}
			}
			if (!puppet::LiftsInCall(static_cast<int>(st->GetLifeState()), puppet::MayUnrestrain(gates::Get().storyRestraint, story))) {
				return;
			}
			st->actorState1.lifeState = RE::ACTOR_LIFE_STATE::kAlive;
			_state = st;
			_before = std::exchange(LiftedInCall(), a_actor);
			static std::atomic<std::uint32_t> s_logged{ 0 };
			if (s_logged.fetch_add(1, std::memory_order_relaxed) < 400) {
				logger::info("replica: {} ({:08X}) restraint off for the engine call only ({}): no frame unrestrained", a_actor->GetName(), a_actor->GetFormID(), a_why);
			}
		}
		~InCallLift()
		{
			if (_state) {
				LiftedInCall() = _before;
				_state->actorState1.lifeState = static_cast<RE::ACTOR_LIFE_STATE>(puppet::LifeAfterCall(true, static_cast<int>(_state->GetLifeState())));
			}
		}
		InCallLift(const InCallLift&) = delete;
		InCallLift& operator=(const InCallLift&) = delete;
		[[nodiscard]] bool Lifted() const { return _state != nullptr; }

	private:
		RE::ActorState*  _state{ nullptr };
		const RE::Actor* _before{ nullptr };
	};

	// (r913, [Experimental] PuppetNoPick / PuppetNoEvaluate) The client's own evaluation of an actor's packages (a release to its own AI):
	// the guards in Npcs.cpp InstallMindGuards pass a call made inside one of these. A depth per thread; made and destroyed in one call.
	inline int& OwnEvaluateDepth()
	{
		static thread_local int s_depth = 0;
		return s_depth;
	}
	struct OwnEvaluate
	{
		OwnEvaluate() { ++OwnEvaluateDepth(); }
		~OwnEvaluate() { --OwnEvaluateDepth(); }
		OwnEvaluate(const OwnEvaluate&) = delete;
		OwnEvaluate& operator=(const OwnEvaluate&) = delete;
	};

	// Hands an actor back to its own AI (an NPC whose authority went quiet, or that we now own).
	// (Never PutCreatedPackage(nullptr): the engine dereferences it - crashed releasing a replica,
	// 2026-10-21. A reset evaluation discards the temporary DoNothing package instead.)
	inline void Unsilence(RE::Actor* a_actor)
	{
		Unrestrain(a_actor, "released to its own AI");
		const OwnEvaluate own;  // (r913: ours, so the mind guards pass it)
		a_actor->EvaluatePackage(true, true);
		a_actor->NotifyAnimationGraph("moveStop");
	}

	// Locomotion: give the behaviour graph the replica's speed and travel direction so the
	// engine plays its own walk/run/strafe animations. a_moving is per-replica state.
	inline void Animate(RE::Actor* a_actor, bool& a_moving, const sk::net::Vec3& a_vel, float a_yaw)
	{
		const float speed = std::hypot(a_vel.x, a_vel.y);  // units/s
		const bool  moving = speed > (a_moving ? 10.0f : 20.0f);  // hysteresis: no flicker near zero
		if (moving != a_moving) {
			a_actor->NotifyAnimationGraph(moving ? "moveStart" : "moveStop");
			a_moving = moving;
		}
		// 0..1 clockwise from facing (0 forward, 0.25 right, 0.5 back, 0.75 left)
		const float dir = sk::net::WrapAngle(std::atan2(a_vel.x, a_vel.y) - a_yaw) / 6.2831853f;
		const float speedOut = moving ? speed : 0.0f, dirOut = moving ? (dir < 0.0f ? dir + 1.0f : dir) : 0.0f;
		a_actor->SetGraphVariableFloat("Speed", speedOut);  // immediate (also feeds diagnostics) ...
		a_actor->SetGraphVariableFloat("Direction", dirOut);
		if (tune::Get("replica.speedhook", 1.0f) != 0.0f) {
			locomotion::Set(a_actor->GetFormID(), speedOut, dirOut);  // ... and where the engine can't overwrite it
		} else {
			locomotion::Clear(a_actor->GetFormID());
		}
	}

	// Remote VR player: the body's head follows where their headset looks, via the engine's own
	// (smoothed) head tracking. Target: 5 m along the HMD's forward (+Y) axis.
	inline void LookWithHmd(RE::Actor* a_actor, const sk::net::Pose& a_pose)
	{
		auto* process = a_actor->GetActorRuntimeData().currentProcess;
		if (!process) {
			return;
		}
		constexpr float kMetre = 70.0f;  // units
		const auto      fwd = sk::net::Rotate(a_pose.hmd.rot, { 0.0f, 1.0f, 0.0f });
		const auto      root = a_actor->GetPosition();
		RE::NiPoint3    target{ root.x + fwd.x * 5.0f * kMetre, root.y + fwd.y * 5.0f * kMetre,
			   root.z + a_pose.hmd.pos.z * kMetre + fwd.z * 5.0f * kMetre };
		process->SetHeadtrackTarget(a_actor, target);
	}

	// Places a live replica at its interpolated root and animates it. a_animate: drive locomotion.
	// Tunables: replica.update3d (0 skip, 1 warp, 2 no-warp), replica.setpos (0/1)
	inline void Drive(RE::Actor* a_actor, bool& a_moving, const sk::net::Sampled& a_s, bool a_animate)
	{
		const auto& p = a_s.pose;
		if (tune::Get("replica.setpos", 1.0f) != 0.0f) {
			a_actor->SetPosition(RE::NiPoint3{ p.rootPos.x, p.rootPos.y, p.rootPos.z }, true);  // authority's engine grounded it
		}
		a_actor->SetAngle(RE::NiPoint3{ 0.0f, 0.0f, p.rootYaw });
		if (const float u = tune::Get("replica.update3d", 1.0f); u != 0.0f) {
			a_actor->Update3DPosition(u == 1.0f);  // move the visible model, not just the ref
		}
		if (a_animate) {
			Animate(a_actor, a_moving, a_s.velocity, p.rootYaw);
		}
	}
}
