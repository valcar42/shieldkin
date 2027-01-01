#pragma once

#include "sk/net/Protocol.h"
#include "sk/net/StatePipe.h"

#include <optional>
#include <string>

namespace shieldkin::statepipe
{
	// The state-change pipeline, the game's side (docs/design/state-pipeline.md; [Experimental] StatePipe=1, the server run with
	// --state-pipe). One path for every world state change whatever caused it:
	//   capture      engine event sinks, cause-agnostic: TESOpenCloseEvent (doors), TESLockChangedEvent (locks), TESDeathEvent (deaths);
	//                TESActivateEvent only to know who used a lock last; TESCellAttachDetachEvent and TESResetEvent as loads.
	//   attribution  sk::net::state::Attribute: our player's doing, an actor whose AI runs here, or a causer-less change in a cell we own.
	//   mirror       sk::net::state::Mirror: the server's sets applied in its order, our own changes optimistic and settled by the echo.
	//   apply        a door is set with SetOpen, a lock with Lock, once the reference has been loaded 1.5 s (its cell's scripts set it up
	//                first), re-tried with a backoff and again at every load while the ledger differs; a death through DeathRelay's holder.
	// The old per-class paths stand down for a class the pipeline owns (Owns): Doors.cpp stops telling hinged doors' open/lock state,
	// DeathRelay stops telling deaths; both still apply what older games send.
	void Install();
	// A save loaded or a new game began (Plugin.cpp kPostLoadGame / kNewGame): the save's own crime state may be conformed again, for a while.
	void OnGameLoaded();
	// (SKSE's Papyrus registration, at load; StatePipeTraps) ObjectReference.BlockActivation in place of the engine's: a trap trigger this game
	// holds blocked stays blocked when its own script lifts the block to fire (Tripwire), so no game's engine springs a trap on its own
	bool RegisterPapyrus(RE::BSScript::IVirtualMachine* a_vm);
	void Update(bool a_underMenu = false);             // per frame (game thread); true: from the menu pass, a pausing menu is up (r1126)
	void OnModEvent(const sk::net::ModEvent& a_event);  // any thread

	// The pipeline carries this class in this session: the gate is on, the class is built, and the server answered (`ready`) at least once.
	bool Owns(sk::net::state::Cls a_cls);
	// (game thread) The ledger held here is this connection's, replayed (`ready`) and not lost since (Mirror::Live): a fact held for later
	// (DeathRelay's deaths) is applied only then, so an old run's is never applied before the new run's first word forgets it.
	bool LedgerLive();
	// (game thread; mq-run round 103) the ledger's value for this class and subject, -1 when it has none (a fresh run, a replay without it)
	std::int32_t LedgerValue(sk::net::state::Cls a_cls, std::uint32_t a_subject);
	// (game thread; r1095) what the server last told of this thing's enable: a `set` still in the inbox (Quests.cpp runs before us in a frame), else the
	// ledger's; none when the server's own word never set it.
	std::optional<std::int32_t> ToldEnable(std::uint32_t a_subject);
	// (r1093, MarksNewRun) a map marker on our map only because the last server's party had it: no word of ours to this one
	bool OldRunMark(std::uint32_t a_serverForm);
	// (game thread; r1000) seconds since this reference's 3D last loaded here; none: loaded before this game saw it load.
	std::optional<double> LoadedFor(std::uint32_t a_subject);

	// (Story.cpp's 1.5 s world report, game thread) a reference the divergence detector compares: its enabled state is captured here (no engine
	// event says when a reference is enabled or disabled; qMQ302a's 31 `enabled` divergences). Trigger volumes are each game's own.
	void OnWorldRef(std::uint32_t a_serverForm, RE::TESObjectREFR* a_ref, std::uint8_t a_flags);

	// (TownCalm, game thread) a foe of the party, the party's word (sk::net::coop::PartyFoe): the server fights the party with it, or this engine
	// has it hostile to our player and either it has no crime faction (a wolf, a bandit) or the party has a fact for it (a `hostile` or player
	// `target` fact, our crime still being told, our bounty for a guard). A townsperson only this game calls hostile is not one. Eyes, Senses
	// (the pilot's combat brain) and the Story Guardian read it in place of the engine's own IsHostileToActor.
	bool PartyFoe(RE::Actor* a_actor);
	// (OwnFightStop, mq-run round 87) a story NPC with no crime faction whose hostility to our player is this engine's alone (no fight of
	// the server's, no party fact, no shared cause: sk::net::coop::StoryOwnFight): no foe of the party here.
	bool OwnFightOnly(RE::Actor* a_actor);
	// (game thread) why this engine calls the actor hostile to our player (sk::net::coop::HostileWhy bits); 0 with no crime faction.
	std::uint32_t HostileWhyOf(RE::Actor* a_actor);

	// (StatePipeCombat) an NPC fights our player by the party's facts (its owner's target, cleared when it stops or its AI stops anywhere).
	bool InCombatByFacts();

	// (Eyes, game thread; StatePipeTraps) {"<trigger>": seconds since it last fired here (any body's step) or the server's springing of it
	// ran here, ...}, the last 30 s: the pilot's crossing gate holds from the engine's moment (tools/linux/hazards.py CrossingGate)
	std::string TrapsJson();

	std::string Summary();  // "!state"
}

namespace shieldkin::fights
{
	// The server's fights (server-rs/src/fights.rs, the server's --server-combat): once the server said `on`, a hostile NPC's fight is the
	// server's: this game never starts, ends or kills one itself. A console or fixture StartCombat / StopCombat / Kill (and !slay) on an
	// actor becomes a request; the server decides and every game shows its decision (the NPC's puppet, its `target` fact, its group).
	bool On();
	// a request in `shieldkin.fight` (start <npc> <base> <target>, stop <npc>, kill <npc> <killer>, spawn <base>); targets `p0` our player
	void Request(const std::string& a_name, const std::string& a_payload);
	// our player is in that foe's fight (its `group`, server numbering)
	bool InGroup(std::uint32_t a_npc);
	// the server runs that NPC's fight with someone of the party (a group with anyone in it). The server's word, not this game's engine:
	// a puppet the server fights the party with is a foe here whatever its own hostility says (the Bleak Falls boss 0009BCD6, risen from his
	// sarcophagus by the server, is IsHostileToActor false and out of combat in every game: no bot fought him and no blow on him was told)
	bool Fighting(std::uint32_t a_npc);
	// the server's fight of that NPC has that player in it (its `group`; round 424, FightWord.h: the fight between that NPC and that player)
	bool With(std::uint32_t a_npc, std::uint16_t a_player);
}
