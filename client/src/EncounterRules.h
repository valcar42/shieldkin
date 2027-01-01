#pragma once
// World encounters while the server runs the story (client/src/Story.cpp, `[Experimental] OwnEncountersStop`). A game's own Story
// Manager starts a world encounter (WE01, WEJS24, WERoad07 ...) from that game's location change, its aliases filled from that game's
// surroundings: the other games have no such encounter (mq-run round 46, leg 1's WE01 / WEJS24), against "the same on every screen".
// The server refuses such a quest's reports (story.rs `foreign_encounter`); this is the game's half: it stops an encounter its own
// engine started, unless the server started it (the server set one of its stages: its seeded WEJS21 / WERoad07 / WE100, or one its
// own Story Manager runs later). Engine-free so client/test/encounter_rules_test.cpp checks it.
#include <cctype>
#include <string_view>

namespace shieldkin::encounters
{
	// A world encounter by its editor id (the catalogue's bindings.txt: every quest with WEScript but one matches, plus Dragonborn's
	// DLC2WE00/11-15, encounters without it): WE, then letters, then digits, then at most one lower-case letter -- WE01, WE100, WEJS24,
	// WERoad07, weroad08, WERJ01, WEDL01b, WEDLVigilOfStendarr01, WEWIKill06, DLC1WEDB01, DLC1_WESC01, DLC2WE00, DLC2WESL01 -- and
	// WEBountyCollectorQST. Not WE100ObjA (WE100's objectives), WEParent, WEThalmorDialogue, nor Weapon01 ("WE" or "we", one case).
	inline bool IsEncounterId(std::string_view a_edid)
	{
		if (a_edid == "WEBountyCollectorQST") {
			return true;
		}
		std::string_view e = a_edid;
		for (std::string_view pre : { std::string_view("DLC1_"), std::string_view("DLC1"), std::string_view("DLC2") }) {
			if (e.substr(0, pre.size()) == pre) {
				e.remove_prefix(pre.size());
				break;
			}
		}
		if (e.size() < 3 || !(e.substr(0, 2) == "WE" || e.substr(0, 2) == "we")) {
			return false;
		}
		std::size_t i = 2;
		while (i < e.size() && std::isalpha(static_cast<unsigned char>(e[i]))) {
			++i;
		}
		// (letters swallowed greedily: back up over none, digits must follow them)
		const std::size_t digits = i;
		while (i < e.size() && std::isdigit(static_cast<unsigned char>(e[i]))) {
			++i;
		}
		if (i == digits) {
			return false;
		}
		if (i < e.size() && std::islower(static_cast<unsigned char>(e[i]))) {
			++i;
		}
		return i == e.size();
	}

	// Whether this game stops a quest its own engine has just started: the gate is on, the server runs this game's story, the quest
	// is a world encounter (its script is WEScript, or its editor id says so), and the server did not start it.
	inline bool StopsOwnStart(bool a_gate, bool a_serverRuns, bool a_encounterScript, std::string_view a_edid, bool a_serverStartedIt)
	{
		return a_gate && a_serverRuns && !a_serverStartedIt && (a_encounterScript || IsEncounterId(a_edid));
	}

	// ([Experimental] OwnSpawnQuestsStop; mq-run round 81) A quest this game's own engine started that makes actors of its own (a Ref
	// alias filled by "create reference to object" of an actor base) while the server runs the story, the server not its starter: the
	// actors would exist in this game only, fight here only and be nobody's to decide (leg 9, batch-1128-1729: Dragonborn's
	// DLC2CultistAmbush 0403546D in Freya's game; its Cultists FF000E10 / FF000E1D killed Alvor and two Whiterun guards on her screen for
	// 45 minutes, and her game crashed on one at SkyrimVR.exe+0A5703C). It is stopped, as a world encounter is: a game must not spawn its
	// own actors, the server is the only authority. Never the story's own quests (a_storyQuest: the main quest's type), never one the
	// server started (one of its stages came from the server).
	inline bool StopsOwnSpawnStart(bool a_gate, bool a_serverRuns, bool a_createsActors, bool a_storyQuest, bool a_serverStartedIt)
	{
		return a_gate && a_serverRuns && a_createsActors && !a_storyQuest && !a_serverStartedIt;
	}

	// ([Experimental] OwnQuestStartsStop; r886, 12-20, roadmap categories 3 and 4: default-deny) Any quest this game's own engine
	// starts (its Story Manager on a location change, an item added, a kill, a skill; a fragment or a script of its own) while the server
	// runs the story is not the story: the server's Story Manager runs the same events (sk-papyrus host.rs CLOC, SKIL, script events,
	// NVPE) and tells every game what it started (story.rs `sm_start_calls`, SK_SM_START_RELAY). The two rules above were allow-lists
	// of what to stop (world encounters, actor-making quests); this is the deny-by-default form: every such start is stopped unless the
	// server started it (it set a stage, sent `Quest.Start`, or its stage ledger has the quest). Never a main-quest-type quest
	// (strict.rs guard 1: refused, never stopped in a game). The grace: the server's own start for the same event (the same location
	// change reported a moment later) can arrive after this game's; a Run Once quest stopped here could not start again, so the stop
	// waits kOwnStartGrace s and is decided then.
	enum class OwnStart
	{
		kKeep,  // the server's (or not ours to stop)
		kWait,  // within the grace: decide again next frame
		kStop   // the game's own start, the grace over: stop it here
	};
	inline constexpr double kOwnStartGrace = 3.0;
	// (r1088, 12-27, [Experimental] ServerStartKept) The two rules above stopped such a start on the next frame and knew the server's own
	// start only by a stage it had set. A story-event quest the server starts stands at stage 0 (it is told by `ShieldKin.EventQuest`), so each
	// game stopped its copy of a quest the server was running, and the engine's Stop set the quest's shutdown stage 255 there (build 472,
	// stall-mq106-35-goodbye: DLC2CultistAmbush 0403546D, told at 16:39:52.409, stopped at .448, 255 at .490; server 0). Now any start the
	// server told counts, and one it has not told yet waits kOwnSpawnGrace: the same event's start reaches the game some 40 ms either side of
	// its own. Shorter than kOwnStartGrace, as these make actors nobody else sees: the show budget (sk/net/StatePipe.h kShowBudget, 1.0 s).
	inline constexpr double kOwnSpawnGrace = 1.0;
	inline OwnStart OwnQuestStart(bool a_gate, bool a_serverRuns, bool a_storyQuest, bool a_serverStartedIt, bool a_stillRunning, double a_since,
		double a_grace = kOwnStartGrace)
	{
		if (!a_gate || !a_serverRuns || a_storyQuest || a_serverStartedIt || !a_stillRunning) {
			return OwnStart::kKeep;
		}
		return a_since < a_grace ? OwnStart::kWait : OwnStart::kStop;
	}

	// ([Experimental] UnknownFoeHarm; round 81) Whether a server puppet's blow (a server NPC's copy here) lands on a local actor that the
	// server does not know (a run-time FF reference that is no ShieldKin spawn, no replica, no player's body) and that is hostile to our
	// player. Its health is this game's own: "the server decides its health" holds for nobody, and the puppets' blows made visual only
	// kept leg 9's Cultists unkillable and hostile on one screen for 45 minutes. An actor the server does not know is never both
	// unhurtable and hostile: the blow lands.
	inline bool UnknownFoeTakesBlow(bool a_gate, bool a_runtimeRef, bool a_knownToServer, bool a_hostileToPlayer)
	{
		return a_gate && a_runtimeRef && !a_knownToServer && a_hostileToPlayer;
	}

	// ([Experimental] UnknownFoeReport; mq-run round 90) A hostile actor this game has that the server does not know (unknown-foe-harm,
	// batch-1129-0225/a841e7cf: Bjorn's own Bandit Marauder FF000D6C downed Bjorn for real and "killed" the other two players' bodies
	// on his screen while the server knew nothing of it). The game that has it tells the server (`shieldkin.foe unknown`); the server
	// adopts it (its own actor, shown in every game) when it can, else tells that game to remove it (`shieldkin.foe remove`); until
	// then it harms nobody. Which actor is one: a run-time (FF) reference that is no ShieldKin spawn or replica (not known to the
	// server), alive, hostile to our player or fighting, and never a story actor (a quest's alias, essential), a unique NPC's copy or
	// a summon commanded by a player (never remove or replace story NPCs).
	inline bool IsUnknownFoe(bool a_gate, bool a_runtimeRef, bool a_knownToServer, bool a_storyActor, bool a_unique, bool a_playerCommanded, bool a_dead,
		bool a_hostileOrFighting)
	{
		return a_gate && a_runtimeRef && !a_knownToServer && !a_storyActor && !a_unique && !a_playerCommanded && !a_dead && a_hostileOrFighting;
	}

	// (r1008, [Experimental] DismissedNotFoe) Is it told to the server? Not one on its way out: a server's actor the server has just taken away
	// (Spawns.cpp Update: its NetId forgotten and the reference disabled in one call) stays in the high-process list for the 40 to 75 ms the
	// engine needs to take its 3D down, with no NetId, hostile: each game reported each dismissed familiar there (p460-probe-r979-summon-h).
	inline bool UnknownFoeTold(bool a_gate, bool a_unknownFoe, bool a_disabled, bool a_deleted) { return a_unknownFoe && !(a_gate && (a_disabled || a_deleted)); }

	// An unknown foe's engine hit, while the server has not answered for it: refused whole, whoever the target (our player, a body, a
	// puppet, a local actor). Off: as before (its hits on our player land; on a body or a puppet visual only).
	inline bool UnknownFoeHitRefused(bool a_gate, bool a_attackerUnknownFoe) { return a_gate && a_attackerUnknownFoe; }

	// The server's word `remove` is carried out on a reference only while it is still such an actor: a run-time reference, not known to
	// the server, never a story actor (the same tests as IsUnknownFoe's, hostility aside: a foe that calmed down goes too).
	inline bool RemovesOnServerWord(bool a_gate, bool a_runtimeRef, bool a_knownToServer, bool a_storyActor, bool a_unique, bool a_playerCommanded)
	{
		return a_gate && a_runtimeRef && !a_knownToServer && !a_storyActor && !a_unique && !a_playerCommanded;
	}

	// A report is sent when the foe is first seen and again every kFoeReportAgain seconds while the server has not answered (the
	// server keys it by the game and the form: a repeat is answered alike, never adopted twice).
	inline constexpr double kFoeReportAgain = 10.0;
	inline bool ReportDue(bool a_answered, double a_lastSent, double a_now) { return !a_answered && (a_lastSent < 0.0 || a_now - a_lastSent >= kFoeReportAgain); }

	// (mq-run round 97) How the server's `remove` is carried out: disabled on the frame of the word, marked deleted only later, once
	// the engine has taken its 3D down (Utils.h MayDeleteRetired, the same rule as a removed body's). Round 90 did Disable + SetDelete
	// in one frame on live, fighting actors; the next frame's actor update read the freed reference and crashed the game
	// (SkyrimVR.exe+0714EB2 `cmp [rcx+0x1F0]`, R15 the removed "Bandit" / "Bandit Chief" with form id 0): Bjorn and Freya both at
	// 09:25:42 in stall-mq104-70-kill (batch-1129-0917/da7a2163, crash-2026-11-29-09-25-42.log in prefixes 12 and 13; the dragon's
	// death and the MQ104 stage then reached no one but the host), Bjorn at 08:29:34 in the candidate (batch-1129-0809/aa9ad16f).
	// A word repeated for a reference already disabled or on its way out is not carried out again (Bjorn removed his Bandit Chief
	// twice in the candidate). Each frame, for a reference on its way out:
	enum class FoeRemoval
	{
		kDrop,     // forget it: gone, deleted already, or the form id is another reference's now (a load reused it)
		kDisable,  // enabled again (by the engine or a script): disabled again
		kWait,     // its 3D is still in, or not kFoeDeleteAfter s yet: wait
		kDelete,   // its 3D is down: marked deleted now
	};
	inline constexpr double kFoeDeleteAfter = 2.0;
	inline FoeRemoval FoeRemovalStep(bool a_present, bool a_sameBase, bool a_deleted, bool a_disabled, bool a_is3DLoaded, double a_ageS)
	{
		if (!a_present || !a_sameBase || a_deleted) {
			return FoeRemoval::kDrop;
		}
		if (!a_disabled) {
			return FoeRemoval::kDisable;
		}
		return a_is3DLoaded || a_ageS < kFoeDeleteAfter ? FoeRemoval::kWait : FoeRemoval::kDelete;
	}
	// The word itself: carried out (disabled now, on its way out) only for a reference not already on its way out, not disabled or
	// deleted already. Never deleted on the frame of the word: that is FoeRemovalStep's, frames later.
	inline bool FoeRemovalStarts(bool a_onItsWayOut, bool a_disabled, bool a_deleted) { return !a_onItsWayOut && !a_disabled && !a_deleted; }
}
