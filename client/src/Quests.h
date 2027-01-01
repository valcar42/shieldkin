#pragma once

#include "sk/net/Protocol.h"

#include <optional>
#include <string>
#include <string_view>

namespace shieldkin::quests
{
	// Quests the server runs (PLAN M1). When the server says so at join, this game no longer runs the
	// stage fragments (QF_*) of any quest: the server does, and sends what they ask of the engine as
	// commands, which run here as the same Papyrus natives. Stages set here (a trigger, a scene, a
	// conversation) go to the server as requests; stages the server sets are applied here without
	// running their fragments. Seats and spots for "the player" come per player (ShieldKin.SeatOffset,
	// ShieldKin.Nudge). On SE/AE, the VR-only natives the VR scripts use are translated.

	void Install();  // VM hook (after data load)
	void Update();   // per frame (game thread): run queued commands and stages, keep the seat

	// From the network (any thread).
	void OnWelcome(bool a_serverRunsQuests);
	// (r1033, [Experimental] NewServerNewWorld) the welcome did not resume our session: the last server's alias holds and event quests are over (net thread)
	void OnNewSession();
	void OnCaps(std::string_view a_caps);  // the server's caps after the Welcome (the host-puppet handshake: the word `host_puppet`)
	// (r497) As a puppet world host, does this game's engine run this server quest's stage fragments itself (it says `ran` before its
	// report: PuppetRules.h HostSaysRan)?
	bool SeatMarkersSaid();  // (r1032) the server's caps said `seat_markers`: it tells which marker of its furniture each actor sits on
	bool HostSaysRan(std::uint32_t a_serverQuest);
	void OnCommand(sk::net::EngineCmd a_cmd);
	void OnServerStage(std::uint32_t a_quest, std::uint16_t a_stage);
	// (r1065) The server runs this quest (server numbering): it told a stage of it. Forgotten at a new session. Any thread, under any lock.
	void NoteServerQuest(std::uint32_t a_quest);
	// (r1085) ... and it said a stage of it just now: one below what the quest shows here is put on at once (StagePutBackNow). Any thread.
	void NoteServerStage(std::uint32_t a_quest);
	void ForgetServerQuests();
	// Another game's two-state activator (a gate, a bridge) settled after an activation there.
	void OnWorldEvent(const sk::net::ModEvent& a_event);
	// (the state pipeline) a two-state activator's isOpen (none: not one, or its script isn't bound); and the ledger's state for one, set
	// with its script's SetOpen once it is loaded and while it differs. Game thread.
	// (r978) The server named `a_server`'s OnActivate as its own to run (`shieldkin.trig use`, whole): our press on it is the server's input.
	bool UseIsServers(std::uint32_t a_server);
	// (r1063) Our engine's own report of a stage went to the server: once the quest stands at the ledger's again here, that is said too
	// (`shieldkin.stage shows`, StageShown). Any thread.
	void StageReported(std::uint32_t a_server, std::uint16_t a_stage);

	// (r974) Our engine is about to run (a_on) an activation the server told it to: that one OnActivate is not dropped (OwnUseScriptsStop).
	void ToldActivation(RE::FormID a_local, bool a_on);

	std::optional<bool> TwoStateOpenOf(RE::TESObjectREFR* a_ref);
	// (mq-run round 286, sk::net::state::TwoStateReport) it is moving (its script "busy"), or a told value is being put on it here (its SetOpen
	// waiting or on its way): a causer-less reading of it now is not news. Game thread.
	bool TwoStateQuiet(RE::TESObjectREFR* a_ref, bool a_ownUse = false);  // (a_ownUse: our activation of it is being watched: its heading is told while it moves)
	void                WantTwoState(std::uint32_t a_serverForm, bool a_open);

	// The server runs the quests only of a game in progress (after New Game or a load): the boot and the
	// main menu run their own quests here, as always (Skyrim VR's menu needs its own).
	void OnGameStarted();
	void OnMainMenu();

	// Cross-play: the server's form ids are numbered by its load order; this game's may differ after the
	// DLCs (VR has SkyrimVR.esm, SE/AE Creation Club masters). Mapped by plugin name; 0 = not in this game.
	void          OnLoadOrder(std::vector<std::string> a_plugins);  // any thread
	std::uint32_t ToLocal(std::uint32_t a_serverForm);
	bool          LoadOrderMapped();  // (r1020) the server's load order is known here: before it ToLocal gives the id back as it is
	// (r1014) The actor this game's own engine holds in a quest's alias, or nullptr; a_held: the server holds the alias with a spawn of its own
	// (ShieldKin.ServerHolds: its body is that spawn). Game thread.
	RE::Actor* AliasHolder(std::uint32_t a_serverQuest, std::int32_t a_alias, bool& a_held);
	// (r1023, r1024) The NetId of the spawn the server holds that alias with (ShieldKin.ServerHolds), 0: none, and none while this game does
	// not take the server's holds (StoryFoesServer off). Game thread.
	std::uint32_t HeldAs(std::uint32_t a_serverQuest, std::int32_t a_alias);
	std::uint32_t ToServer(std::uint32_t a_localForm);

	// Story choices the party votes on: their stage fragments wait (in every game, the host's too) until the
	// server sets that stage, the party's pick.
	void OnDecisions(sk::net::Decisions a_decisions);  // any thread

	bool ServerRuns();     // the server runs this game's quests right now
	bool ServerSaidSo();   // ... or will, once a game is in progress
	// (mq-run round 301, [Experimental] TalkStageFirst) the server's stage of this (local) quest that this game has not applied yet (one
	// still queued here, else the ledger's), nullopt when the quest is at it here; asks the stage mirror to set it at once. Game thread.
	std::optional<std::uint16_t> StageBehind(RE::FormID a_localQuest);
	// The server set a stage of this quest (server numbering) in this session: the server started it (its seeded encounters,
	// a quest its story starts by a stage). Any thread.
	bool ServerSetStageOf(std::uint32_t a_serverQuest);
	// (r886, OwnQuestStartsStop) the server started this quest (server numbering): it set a stage, sent Quest.Start / SetStage, or its stage
	// ledger has it. Any thread.
	bool ServerStarted(std::uint32_t a_serverQuest);
	// A stage this game is applying for the server (not a request to send back).
	bool Applying(std::uint32_t a_quest, std::uint16_t a_stage);

	// Dev: "!quests" summary.
	std::string Summary();

	// The player's controls as the engine has them (ControlMap's enabled groups, restraint, vehicle, furniture,
	// knock state, package) and this game's seat / spot holds: "!controls", and logged after every command
	// that changes them.
	std::string ControlsState();
	bool        MovementEnabled();

	// (mq-run round 316, [Experimental] ComingFact) the NPCs walking to greet a player, as the server last said (`shieldkin.story coming`):
	// the eyes' "coming" array (ComingRules.h; "[]" with the gate off). Any thread.
	std::string ComingJson();
}
