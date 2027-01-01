#pragma once

#include "sk/net/Protocol.h"
#include <cstddef>
#include <cstdint>

#include <string>

namespace shieldkin::brawl::bodies
{
	// BRAWL's driven bodies: the server's ragdolls, shown in this game (docs/design/brawl.md, "Server ragdolls";
	// docs/design/replication.md 1b). Ragdolls are model physics: the server simulates them (sk-sim, Rapier) and every
	// game, the host's included, renders the same bone poses. This module is the renderer:
	//   - the body stream (kBody messages: pose, rest, sync, end, skel) goes into sk-sim's own body view
	//     (server-rs/sk-sim/src/bodies.rs through the C ABI in sim/sk_sim.h), which keeps the frames and interpolates them
	//     on the server's tick timeline, the same code the headless bots' identity tests run;
	//   - for each streamed ragdoll whose actor is loaded here, the actor's own Havok ragdoll is taken over: its rigid
	//     bodies are placed at the server's pose every frame with the server's velocities (so the engine's rules that read
	//     body speeds, the knock-down's get-up when still, see the server's motion), the engine's own powering of them
	//     toward the animation (the ragdoll driver's driveToPose, +0xB266AB: Brawl.cpp's hook asks `Driving`) is skipped,
	//     and its ragdoll driver poses the skeleton from the bodies. A dead actor's engine ragdoll is already in the world;
	//     a knocked-down (living) one is put there by the engine's PushActorAway with no force;
	//   - an `end` (the actor stood up on the server) or the stream forgetting the body hands the actor back to the engine.
	// Lifecycle rules as Brawl.cpp (L1, L2, L5): no engine pointer kept across frames (bodies are keyed by the server's
	// entity, actors looked up by form each frame), every actor validated in this frame and this world before any write.
	// [Experimental] ServerBodies=0 turns it off. Inert until the server streams a body (only server-driven NPCs ragdoll).
	//
	// Not done here (later steps): the player's own hits predicted locally (the DLL runs sk-sim: it could start the
	// ragdoll this frame and blend to the server's stream); loose items are tracked by the view but not yet drawn.

	void OnMessage(const std::uint8_t* a_data, std::size_t a_size);  // net thread: a kBody message (Protocol.h)
	void OnModEvent(const sk::net::ModEvent& a_event);  // net thread: `shieldkin.fight knock` (r979, FightKnockRules.h)
	void Update();                                      // game thread, every frame
	void ForgetOldRun();                                // any thread: a new run of the server (StatePipe's epoch): the body view starts again
	bool Command(const std::string& a_cmd);             // "!bodies": stats

	// Any thread (the animation job threads' driveToPose hook): is this hkbRagdollDriver one we drive this frame? The
	// addresses are compared only, never dereferenced (published by Update on the game thread).
	bool Driving(std::uintptr_t a_driver);

	// Game thread: does BrawlBodies own this actor now (a streamed ragdoll here, or one handed back whose restraint is
	// still to be put back)? The NPC puppets leave it alone meanwhile (Npcs.cpp).
	bool Owns(RE::FormID a_form);
	// Game thread (round 15, KnockHoldRules.h WarpWeight): an actor held for the engine's get-up after a server knock-down whose
	// `end` carried the server's get-up time: true, with the share of that time done on the server tick this game shows (the
	// puppet moves the actor's place and heading that share of the way to the server's: Npcs.cpp)
	bool GetUpWarp(RE::FormID a_form, float* a_w);
	void CountSkippedDrive();  // the hook skipped the engine's driveToPose for one of ours

	// Any thread (the knock state's still-test hook, +0x687164 -> +0x600DF0): 0 = not ours (the engine's own test), 1 = the
	// server holds this actor knocked down (not still), 2 = the server's `end` released it (still: get up now). The address
	// is compared only, never dereferenced (published by Update). KnockHoldRules.h has the rule.
	int StillFor(std::uintptr_t a_actor);

	// Any thread (the KnockExplosion entry hook; gate PuppetNoLocalKnock): this actor's engine knock-down is the one BrawlBodies
	// asked for to take the server's knock-down over (its token PushActorAway, until the engine has it down). Published by
	// Update (form ids, compared only).
	bool KnockAsked(std::uint32_t a_form);

	// Any thread (the KnockExplosion entry hook; r907, [Experimental] KnockLiftInCall): this call is BrawlBodies' own asked knock-down:
	// the hook lifts the puppet's restraint for it when the call does the work itself (KnockProbe.cpp WorksHere). False with KnockLiftInCall=0.
	bool KnockLiftAsked(std::uint32_t a_form);
	// This is the thread Update runs on (r907's test of the same, wrong: KnockLiftByEngine=0).
	bool OnUpdateThread();

	// Game thread (gate Rock): the server's Rock on `a_target` (sk-sim impact::rock, event 20): a blow that left it standing,
	// the same numbers in every game. The upper spine tips along `a_bearing` (the lurch's heading, radians) by the struck
	// body's speed change `a_pointDv` (m/s; FlinchRules.h RockPeakDeg); a recovery step of `a_step` m (the server moved an
	// NPC's feet; its stream carries them) also plays the engine's stagger clip, unless the server's own stagger (effect 12)
	// was just shown on it.
	void Rock(RE::Actor* a_target, float a_bearing, float a_pointDv, float a_step, float a_secs);
	// Game thread: the server's stagger (effect 12) was just played on `a_form` (a Rock in the same moment plays no second clip)
	void StaggerShown(std::uint32_t a_form);

	// Any thread (the graph post-physics node-write hook, +0xB269D7 -> +0xB3C260; gate BoneWrite): rewrite `a_pose` (a copy
	// of the graph's local pose, `a_count` hkQsTransforms of its animation skeleton) so that the bones the server streams
	// are at the stream's pose for this frame (BoneWriteRules.h), against the graph's own worldFromModel. The graph's
	// address is compared only; the targets and the parent table were published by Update on the game thread this frame.
	// Returns how many bones it rewrote (0: not ours, nothing to do: the hook passes the engine's own pose on).
	bool WantsBones(std::uintptr_t a_graph);

	// Game thread: an NPC the server (or the authority) says is dead dies here. With DeathRagdoll (and ServerBodies) it is the
	// engine's own kill with an instant ragdoll (Actor::KillImpl, ragdollInstant), so its corpse's ragdoll is in the world,
	// by the engine's own lifecycle, for the server's death stream to drive; otherwise KillImmediate (batch-1120-0736 and
	// -0858: the puppets' corpse "waits: body in the world no, dead here yes", never drawn). Logs which.
	void KillHere(RE::Actor* a_actor, const char* a_why);
	// Game thread (r1177, CorpseRules.h StepHold): a dead actor's own ragdoll that the server does not stream. The root body's place and speed (game units);
	// false: not dead, no ragdoll of ours to write here this frame (no 3D, another world, out of the world, keyframed), or the server's stream has it.
	bool CorpseRoot(RE::Actor* a_actor, float (&a_at)[3], float (&a_vel)[3]);
	// Every rigid body of it by the one offset, its turn kept; a_dv added to each body's speed, or (a_stop) each at rest. False: as above, nothing written.
	bool CorpseShift(RE::Actor* a_actor, const float (&a_shift)[3], const float (&a_dv)[3], bool a_stop);
	// a_site (round 28, counted by site and kind for the stats line "bone writes by site"): 0 the post-physics write (BoneHook),
	// 1 the generated pose's (AnimBoneHook), 2 the kept pose's (CachedBoneHook)
	int  WriteBones(std::uintptr_t a_graph, void* a_pose, std::uint32_t a_count, const void* a_worldFromModel, int a_site = 0);
}
