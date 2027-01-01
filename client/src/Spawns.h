#pragma once

#include "ServerMadeRules.h"
#include "sk/net/Protocol.h"

#include <map>
#include <optional>
#include <vector>

namespace shieldkin::spawns
{
	// Runtime-spawned actors (battles, DM summons) don't exist in other players' load orders, so the
	// spawner announces each one under a NetId (sk::net::MakeNetId) with its base record and kit.
	// Receivers place the same base exactly once per NetId (anti-dupe: idempotent spawn) and drive it
	// from NPC batches like any replica.

	// Authority (game thread): announce an actor we spawned. Returns its NetId (0 if offline).
	std::uint32_t Announce(RE::Actor* a_actor, RE::FormID a_base, const std::vector<std::uint32_t>& a_items);
	void          Retire(RE::Actor* a_actor);

	// Authority (game thread): place a_base at a_pos in our space and announce it at once (so every game places the same
	// actor), returning it (nullptr if the record or the world is missing) and its NetId. DM Lite's summons (Dm.cpp).
	RE::Actor* Create(RE::FormID a_base, const RE::NiPoint3& a_pos, float a_yaw, std::uint32_t& a_netId);

	// NetId of an actor we spawned and announced (0 if none).
	std::uint32_t NetIdOf(RE::Actor* a_actor);

	// NetId of any announced actor, ours or a replica (0 if it is neither).
	std::uint32_t AnyNetId(RE::TESObjectREFR* a_ref);

	// (r1010, ServerMadeRules.h) What this client knows of a run-time actor: its NetId, whether it was placed here from a Spawn message (or is
	// being placed right now by this thread), and whether the puppet path has not held it yet. Any thread; never waits on this module's lock.
	struct Copy
	{
		std::uint32_t net{ 0 };
		bool          placed{ false };
		bool          fresh{ false };
	};
	Copy CopyOf(const RE::TESObjectREFR* a_ref);
	// (r1033, [Experimental] SpawnOneReach) What ServerMadeRules.h Places and Shows ask of a place, for our player as they stand. Game thread.
	servermade::Reach ReachOf(RE::PlayerCharacter* a_player, std::uint32_t a_mySpace, std::uint32_t a_space, float a_x, float a_y);
	// (r1055, [Experimental] PlaceByCell) Whether the cell a place in our player's space is in is attached in this game. Game thread.
	bool CellLoadedAt(RE::PlayerCharacter* a_player, float a_x, float a_y);
	// (r1098) That cell, or nullptr. Game thread.
	RE::TESObjectCELL* CellAt(RE::PlayerCharacter* a_player, float a_x, float a_y);
	// (r1098, Corpses.cpp) The body made here for a placed character (dead; r1100: or alive) while this game's own reference (a_own; null: not in memory) is not on the
	// screen, or nullptr. Body and RefOf answer with it.
	RE::Actor* StandsIn(std::uint32_t a_id, const RE::TESObjectREFR* a_own);
	// (r1098) What a death is applied to: the body made for it while that one is alive on the screen (r1100), else this game's own
	// reference once it is in memory.
	RE::Actor* OwnElseMade(std::uint32_t a_form);
	// (r1100) The form id of what shows a placed character here: the body made for it while it stands in, else a_own itself.
	RE::FormID ShownForm(RE::FormID a_own);

	// (r1033, [Experimental] NewServerNewWorld) The server welcomed us and did not resume our session (net thread, before anything it tells): another
	// run of it, or one that has forgotten us. Nothing the last one spawned is in its world: records dropped, bodies taken away at the next Update.
	void OnNewSession();

	// The puppet path holds the copy from here on (Npcs.cpp).
	void Taken(std::uint32_t a_netId);

	// Receivers: messages (any thread) and per-frame placement (game thread).
	void OnSpawn(const sk::net::Spawn& a_spawn);
	void OnDespawn(std::uint32_t a_netId);
	void Update();
	// kPreLoadGame (game thread): no reference of ours outlives the load; replicas are placed again after it, ours are despawned.
	void OnPreLoad();

	// Centre of all live, loaded replicated actors (for camera placement), if any.
	std::optional<RE::NiPoint3> Centroid();

	// Whether this reference is a networked spawn here (one we announced or a replica of another game's).
	bool IsNetworked(const RE::TESObjectREFR* a_ref);

	// Whether the server told this game one of MQ105's push trial phantoms (PhantomRules.h IsServerPhantom): it holds the trial, this session.
	bool ServerHoldsPhantoms();

	// The local actor for a NetId (ours or a replica), or nullptr.
	RE::Actor* Lookup(std::uint32_t a_netId);

	// (r1011, [Experimental] ServerMadeShown) The reference this game shows for an id the server named (its load order's form id, or the NetId
	// of a character made at run time), or nullptr. Game thread.
	RE::TESObjectREFR* RefOf(std::uint32_t a_serverId);
	RE::Actor*         ActorOf(std::uint32_t a_serverId);
	// (r1018) ActorOf for a path with a switch of its own; a_gate false: as a form, so a character the server made is never found
	RE::Actor*         ActorVia(bool a_gate, std::uint32_t a_serverId);

	// (r1014, [Experimental] AdoptAliasHolder) The characters the server's quests created whose body here is this game's own actor: the server's id
	// (FDxxxxxx) -> that actor, the whole table each time (Npcs.cpp AdoptHolders). Lookup, RefOf, AnyNetId and CopyOf answer for them.
	using Adopted = std::map<std::uint32_t, RE::NiPointer<RE::TESObjectREFR>>;
	void Adopt(Adopted a_all);
	// (r1126, [Experimental] HoldEndsAdoption) A hold of the server's puts this copy away now: it is no character's body from here on, not from the
	// next Adopt. True when it was one. Game thread.
	bool EndAdoption(const RE::TESObjectREFR* a_put);

	// (r1024, [Experimental] StoryMadeSpawns) Where the server's stream has a character whose spawn waits to be placed (too far when it was told): it
	// is placed there once we are near, not only near where it was made. Game thread.
	void Streamed(std::uint32_t a_netId, std::uint32_t a_space, const RE::NiPoint3& a_pos);

	// The actor for an id of npcs' lists (this game's form id, or one only the spawns know: servermade::Made), or nullptr.
	RE::Actor* Body(std::uint32_t a_listId);
}
