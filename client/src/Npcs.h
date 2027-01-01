#pragma once

#include "sk/net/Interp.h"
#include "RideSeatRules.h"

namespace shieldkin::npcs
{
	// Every client (game thread): snapshot of the load-order actors this engine simulates around
	// the player. The server picks one owner per actor (the world host whenever it has it).
	// a_includeReplicas: the world host reports everything, which claims ownership from others.
	// Split into packet-sized batches (a battle easily exceeds one).
	std::vector<sk::net::NpcBatch> Sample(std::uint32_t a_tick, bool a_includeReplicas);

	// Entries the server relays to us are actors someone else owns: feed them (any thread) ...
	void OnBatch(const sk::net::NpcBatch& a_batch);
	// ... and drive the replicas each frame (game thread). Actors whose owner goes quiet (or that
	// we now own) are released back to local AI.
	void Update();
	// How many times Update has written the replicas (any thread): the vote's hold measures its NPCs from the first write after the
	// world's clock stopped (Vote.cpp), not from the frame before it.
	std::uint64_t DriveFrames();
	// A server-scaled NPC's refScale put back to the server's, the field only (game thread; its own lock, never Npcs' g_lock, so
	// BrawlBodies may call it under its own): called by BrawlBodies on every frame of a streamed body, from the knock's first frame
	// and before the link-up, where something on the engine's knock-down path resets refScale (ragdoll.md round 14).
	void KeepServerScale(RE::Actor* a_actor);

	// The server made us these actors' owner: release their replicas at once (any thread).
	void OnOwned(const std::vector<std::uint32_t>& a_formIds);

	// Whether this actor is a replica here (its authority is another game).
	bool IsReplica(std::uint32_t a_formId);

	// Whether the authority's NPC stream says this actor is dead (a replica's kNpcDead): the Story Guardian never restores it
	// (sk::net::coop::GuardianRestores). Any thread.
	bool ServerSaysDead(std::uint32_t a_formId);

	// (r940, [Experimental] RefusedDeathPutBack) the server refused this game's claim that this NPC (its wire id) died: Update puts it back,
	// alive, once the rule lets it (PuppetRules.h RefusedDeathRule). Any thread. A new run of the server forgets what was waiting.
	void DeathRefused(std::uint32_t a_wire);
	// (r967, [Experimental] DeathWordKnown) the server's `killed` of it came (Coop.cpp): the death is the server's, before its stream says so
	void ServerKilled(std::uint32_t a_wire);
	void ForgetRefusedDeaths();

	// Whether the server simulates this NPC (`shieldkin.npc server`): its seat and right hand are the server's facts (the state
	// pipeline's furn and equip, written by the server's sim), never this game's to report. Any thread.
	bool IsServerDriven(std::uint32_t a_formId);

	// (r1011, class Z2; ServerMadeRules.h IsServers) The two questions above asked of an actor here: a copy of a character the server made at run
	// time is asked for by its NetId, and is the server's from its placement on ([Experimental] PuppetServerMade; 0: by its own form id, as
	// before). Never ask them, or any other list of this header keyed by the server's ids, for a raw GetFormID(): use these, or ListId.
	// Any thread; never a wait on a module's lock.
	bool          IsReplica(const RE::TESObjectREFR* a_ref);
	bool          IsServerDriven(const RE::TESObjectREFR* a_ref);
	std::uint32_t ListId(const RE::TESObjectREFR* a_ref);
	// (r1034, [Experimental] PuppetHeldAcrossSwap; PuppetRules.h HeldAcrossSwap) Game thread, for a reference this client itself takes down, rebases,
	// resurrects or shows again; anything but an NPC: nothing (ShowHeld: a bare Enable). HoldAcrossSwap: called BEFORE the engine call; the mind
	// guards hold it from here until Update has restrained it again with its 3D here. ShowHeld: the Enable, of an actor already restrained.
	// a_down: it stays down until our ShowHeld (LeveledPick), so a pass before that does not close the window.
	void HoldAcrossSwap(RE::TESObjectREFR* a_ref, const char* a_why, bool a_down = false);
	void ShowHeld(RE::TESObjectREFR* a_ref, const char* a_why);
	// (r1052, [Experimental] HoldIsOurs; HoldWords.h) Game thread. HoldForWord: HoldAcrossSwap for a story word the VM runs some frames on (a
	// Resurrect); a_tracked: the window stays until WordDone says the call has ended. False: no window of this word's. WordDone(0): nothing.
	bool HoldForWord(RE::Actor* a_actor, const char* a_why, bool a_tracked);
	void WordDone(std::uint32_t a_localForm);
	// Whether our own rule (HoldAi, AwayNoAi) has this actor's engine AI off now.
	bool AiOffByUs(const RE::Actor* a_actor);
	// (r1015) the id an act of our player's on this actor is told to the server with (ServerMadeRules.h ActId); 0: not told. a_gate: its key
	std::uint32_t ActId(const RE::TESObjectREFR* a_ref, bool a_gate);

	// (mq-run round 307) Whether the server flies this dragon now (`shieldkin.npc fly`, held until `-1`): the pilot's people list takes it at
	// any distance while it is loaded here ([Experimental] FlyerSight). Any thread. (The payload's form: a Skyrim.esm dragon's id is its
	// local id.)
	bool ServerFlies(std::uint32_t a_formId);

	// The server's `shieldkin.npc` and `shieldkin.ride` events (the ride's seat table, ...). Any thread. (r882: `lost`, NpcPuppet's owner
	// hand-over, is retired)
	void OnModEvent(const sk::net::ModEvent& a_event);

	// (the state pipeline, StatePipe.cpp) the ledger says this NPC uses this furniture (0: standing): a replica here is seated (or stood
	// up) as the stream would do it; the next batch from its owner still wins. Returns false if it is not a replica here. Any thread.
	bool FurnitureFact(std::uint32_t a_formId, std::uint32_t a_furniture);

	// (round 463, the gym's seat check) the furniture the authority (the server, for a server NPC) last said for this replica here, as it
	// came (not as held by PuppetSeatHeld): the gym compares each game's seat with this timeline. False when not a replica here, or when
	// g_lock is busy on another thread (never waits).
	bool AuthorityFurniture(std::uint32_t a_formId, std::uint32_t* a_furniture);

	// An actor as the activate pick sees it (life state, ragdoll, controller, 3D and collision, the furniture it holds): one log line
	// (the console's `!corpse <id>`, and each replica once, 3 s after it died here). Main thread.
	void LogCorpse(std::uint32_t a_formId, const char* a_why);

	// (the server's fights, StatePipe.cpp) StatePipe wants this puppet fighting here: its combat package is not parked again while it says so
	// (said every pass; lapses 1.5 s after the last). Any thread.
	void HoldInCombat(std::uint32_t a_formId);

	// (r1023, CastInDigest) The body this screen shows for a character a quest of the server's created (FDxxxxxx): the one adopted, the server's own
	// spawn when it holds the alias with one, or the alias's actor for one named earlier in this session and off the list now. nullptr: nobody.
	// Game thread.
	RE::Actor* CastBody(std::uint32_t a_storyId);
	// (r1124) Whether the server has named a character of its story by this alias in this session (its list's `FORM@QUEST.ALIAS`; the server's quest id).
	bool NamesAlias(std::uint32_t a_serverQuest, std::int32_t a_alias);
	// ... and before its StartCombat: a restrained actor takes no new fight, so it is unrestrained for kFightWindow (Update restrains it
	// again; still warped every frame, its swings refused). Game thread.
	void FreeToFight(std::uint32_t a_formId, RE::Actor* a_actor);
	// (r907, [Experimental] FightLiftInCall) The server's fight started on this puppet here: the engine's StartCombat with the restraint off
	// for the call only (Replica.h InCallLift), so no frame of this game's combat AI runs on it. FightLiftInCall=0: FreeToFight's 2 s
	// window, then StartCombat, as before. Whether the engine took the fight. Game thread.
	bool StartFight(std::uint32_t a_formId, RE::Actor* a_actor, RE::Actor* a_target);
	// (r911, [Experimental] PuppetTargetFixed / PuppetFightHolds / PuppetStopRefused; docs/re/AI.md 27) The server's fights as this game
	// shows them: each loaded puppet the server has fighting here (the actor's form id in this game) and the one it fights here, as a
	// handle (validated at each use, never a pointer). The combat mirror (StatePipe.cpp) replaces the whole list every pass; an empty
	// list when it has none. While a puppet is listed the engine's guards hold it: its target selectors are not consulted and its
	// controller's target is the listed one, the engine's stop test is not asked, and a StopCombat on it is refused
	// (not while this game unloads the copy itself: r1078, PuppetUnloadStops). Game thread.
	void SetServerFights(std::vector<std::pair<RE::FormID, RE::ActorHandle>> a_fights);
	// ... the guards themselves: two call sites in Actor::UpdateCombat (+0x62E570), Character's StopCombat (vfunc 0xE7) and the call that
	// brackets the CombatManager's reset. VR 1.4.15 only (each site checked before it is written); on flat nothing is installed and the
	// mirror's once-a-second StartCombat is all that holds the target (a correction). Once, at startup.
	void InstallFightGuards();
	// (r913; docs/re/AI.md 28; [Experimental] PuppetNoProcess, PuppetNoPick, PuppetNoEvaluate) A restrained server NPC in view is not
	// thought for by this game's engine: Actor::Update's two calls of the AI process update are not made for it, the package pick's entry
	// (+0x64C170) picks nothing and Actor::EvaluatePackage's entry (+0x5E3990) is refused, except the client's own release. VR 1.4.15
	// only (each site and entry checked before it is written); on flat nothing is installed and the client's re-park is all there is.
	// Once, at startup.
	void InstallMindGuards();
	// (r1010, PuppetServerMade) DoNothing in the package slot under the run-once one, for a copy just placed (Spawns.cpp).
	void ParkUnder(RE::Actor* a_actor);
	// (r921; docs/re/AI.md 30; [Experimental] PuppetLookServer) Where a restrained server NPC looks is the server's: the engine's own
	// pick of a look target, its path look-ahead point and its turn of the body to the look point (three calls inside
	// Actor::ProcessTracking) are not made for it. VR 1.4.15 only, each site checked before it is written; with the key at 0, and on flat,
	// nothing is installed. Once, at startup.
	void InstallLookGuards();
	// The server's word for one NPC (ShieldKin.Show kind 7; Quests.cpp): a_npc the server's form id, a_what / a_why as PuppetRules.h
	// (kLookNothing / kLookActor / kLookPoint; the head-track slot), a_target `kLookPlayer | player id` or an NPC's server form id,
	// a_turn / a_yaw the body heading the server turned it to (carried by the NPC stream; here for the log), a_ttl seconds the word
	// stands without being sent again. Held per NPC, loaded here or not; "nothing" clears. Game thread.
	void SetServerLook(std::uint32_t a_npc, int a_what, int a_why, std::uint32_t a_target, const RE::NiPoint3& a_point, bool a_turn, float a_yaw, double a_ttl);
	// Puts the held words on the NPCs that are here (4 Hz; from Update).
	void ApplyServerLooks();
	// (r911, evidence for the probes puppet-target-*) The mirror found a puppet whose StartCombat for the server's target has already run
	// here not fighting that one: a_has is the one its controller has, nullptr when it is not in combat at all. This game's engine chose
	// (or ended the fight); logged, the first 200, and not corrected here. Game thread.
	void NoteEngineChose(RE::Actor* a_puppet, RE::Actor* a_server, RE::Actor* a_has);

	// (Talk.cpp) our player's granted conversation with this puppet waits on its pose (a sit state the engine does not talk in,
	// PuppetRules.h): the half-taken seat is let go (standing) and not taken again while HoldForTalk is said (lapses 1.5 s after the
	// last). False if it is no replica here. Game thread.
	bool ForTalk(std::uint32_t a_formId, RE::Actor* a_actor);
	void HoldForTalk(std::uint32_t a_formId);  // any thread

	// (the eyes, mq-run round 74) where the server last said it has this NPC (its batch in our space, `shieldkin.npc place` elsewhere):
	// the space (an interior's cell or an exterior's worldspace), the spot and how long ago. False when it never said. Any thread.
	bool ServerPlace(std::uint32_t a_formId, std::uint32_t& a_space, float (&a_pos)[3], double& a_age);

	// (r490, the eyes' `srvp`) ServerPlace for every server-driven NPC the server has placed, in form-id order, copied into the caller's
	// own rows (no allocation here, nothing kept: form ids only, never an actor). Writes at most a_cap rows; returns how many the server
	// has placed (more than a_cap: the rest were not written). Any thread.
	struct ServerPlaceRow
	{
		std::uint32_t formId{ 0 }, space{ 0 };
		float         pos[3]{};
		double        age{ 0.0 };
	};
	std::size_t ServerPlaces(ServerPlaceRow* a_rows, std::size_t a_cap);

	// (mq-run round 392, RideSeatRules.h) MQ101's ride as the server has it, for the cart a_cart: its horse, the hitch, and the server's
	// pose of the horse now (its stream sampled; `server` false while none has come: the horse's 3D need not be loaded here). False when
	// no hitch names the cart (no ride, or the ride is over). Any thread.
	struct RideView
	{
		std::uint32_t   horse{ 0 }, cart{ 0 };
		rideseat::V3    hitch;
		float           dyaw{ 0.0f };
		bool            server{ false };
		rideseat::Pose  horsePose;  // the server's
		double          age{ 0.0 };  // s since the server's last word of the horse
	};
	bool RideOf(std::uint32_t a_cart, RideView& a_out);

	// (r860) The server's `shieldkin.ride own` fact: true while the players ride MQ101's opening apart, each on its own cart (server
	// owncarts.rs), until the fold. Any thread.
	bool RideOwn();

	// (mq-run round 392, the seats as server facts) A player's seat on the ride by the server's word: its `ride` fact (state class 20,
	// read from the state pipeline's mirror while its ledger is live) names a party slot, the table `shieldkin.ride seats` gives the
	// slot's cart and spot, and the cart's hitch its horse. False when the player does not ride, the table has no such row or no hitch
	// names the row's cart (the ride is over). `ride.server` false: no pose of the server's for the horse yet (cartPose and pose are
	// not set). Our own player and every other one alike (the host is slot 1). Game thread; nothing is kept by the caller.
	struct RideSeatView
	{
		int               slot{ 0 };
		rideseat::SeatRow row;
		RideView          ride;
		rideseat::Pose    cartPose, pose;  // the server's cart, and the seat on it (world)
	};
	bool RideSeatOf(std::uint16_t a_player, RideSeatView& a_out);

	// Hand every replica back to local AI (game thread).
	void ReleaseAll();
	// A save was loaded: what the replicas last heard is from before it (a dead flag kept from the last fight killed the reloaded
	// save's living wolves again, by our hand, and every game took that death: the gym's 11-09 leave scene). The next batch says again.
	void OnGameLoaded();
	// (r1036, PuppetHeldFirstFrames) kPreLoadGame: nobody of the save about to load has been met by a pass of ours
	void OnPreLoad();
	// (r904) whether this game is in a co-op session (PuppetRules.h InCoop: from the first join until the player leaves on purpose); any thread
	bool InSession();
	// (r904, AwayNoAi) before a save is written: what we hold with no AI is saved with its AI on
	void OnSaveGame();
	// (r1033, [Experimental] NewServerNewWorld) the welcome did not resume our session: the created characters the last server named are nobody's (net thread)
	void OnNewSession();
}
