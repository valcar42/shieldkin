#pragma once
// MQ105's push trial phantoms while the server holds the trial (client/src/Quests.cpp `KeepPhantoms`, `[Experimental] ServerPhantomsOnly`).
// The server makes each phantom (NPC_ 0002F2DC) under its own NetId and every game shows that spawn as a puppet (server phantoms.rs,
// mq-run round 58). A Greybeard whose AI runs in this game still casts this game's own summon (his scene package 0002F2DA / 0002F2D9 /
// 0002F2DB): an FF-range phantom on this screen alone, a second target that only this game's player can hit, against "the same on every
// screen". This is the game's half: such a locally summoned phantom is put away. Engine-free so client/test/phantom_rules_test.cpp checks it.
#include <cctype>
#include <cstdint>
#include <string_view>

namespace shieldkin::phantoms
{
	inline constexpr std::uint32_t kPhantomBase = 0x0002F2DC;  // MQ105PhantomFormScript's NPC_
	inline constexpr std::uint32_t kServerNetIds = 0xFE000000;  // the server's own NetIds (server fights.rs SERVER_NETID)
	// How long a local phantom is held back for the server's own spawn to arrive before this game decides the server does not hold the trial
	// (--no-server-phantoms) and shows its own again: the server's spawn comes from the same scene phase as the local summon.
	inline constexpr float kWaitSeconds = 10.0f;

	// Whether a spawn told to this game is one of the server's phantoms (the latch: the server holds the trial).
	inline bool IsServerPhantom(std::uint32_t a_netId, std::uint32_t a_base)
	{
		return a_base == kPhantomBase && (a_netId & 0xFF000000u) == kServerNetIds;
	}

	enum class Fate
	{
		Keep,     // left as the engine has it
		PutAway,  // disabled: the server's phantom is the one shown
		Wait,     // disabled for now: the server's spawn may still be on its way
		Restore,  // this game put it away while waiting and no server phantom came: shown again (the games' own trial, as before)
	};

	// What this game does with its own (not a networked spawn) phantom: a_gate the ini switch, a_serverRuns the server runs this game's
	// story, a_serverHolds a server phantom was told to this game, a_age seconds since this game first saw its own phantom, a_putAway this
	// game disabled it.
	inline Fate Decide(bool a_gate, bool a_serverRuns, bool a_serverHolds, float a_age, bool a_putAway)
	{
		if (!a_gate || !a_serverRuns) {
			return a_putAway ? Fate::Restore : Fate::Keep;
		}
		if (a_serverHolds) {
			return Fate::PutAway;
		}
		if (a_age < kWaitSeconds) {
			return Fate::Wait;
		}
		return a_putAway ? Fate::Restore : Fate::Keep;
	}

	// Whether the fate leaves the copy disabled.
	inline bool Hidden(Fate a_f) { return a_f == Fate::PutAway || a_f == Fate::Wait; }

	// (r1063, 12-26; [Experimental] PhantomScriptServer) Whether this game's Papyrus VM drops an event it was about to send to a phantom's own
	// script. The server's phantom is placed here with PlaceAtMe of the real record, so the engine binds the record's script to it
	// (MQ105PhantomFormScript), and our player's shout runs OnMagicEffectApply on it, on a fallen one too: Kill, IncrementPushTargetCount and, at
	// this game's own third count, SetStage(90). 467's stall-mq105-80-push (batch-1226-0417): two shouts a game, the second over both fallen
	// phantoms, 1 + 2 = 3, and MQ105 90 in all three games with the server's trial at two. The script is the server's alone (server
	// phantoms.rs `hit`): its count, its Kill (the `death` fact) and its stage reach every game from there.
	struct ScriptEvent
	{
		bool             gate{};
		bool             serverRuns{};   // the server runs this game's story now (quests::ServerRuns)
		std::uint32_t    base{};         // the actor's NPC_ record
		std::uint32_t    netId{};        // its NetId here (0: this game's own actor)
		bool             serverHolds{};  // a server phantom was told to this game: the trial is the server's, this game's own summon's script too
		std::string_view event{};
	};
	inline bool DropScript(const ScriptEvent& a_e)
	{
		if (!a_e.gate || !a_e.serverRuns || a_e.base != kPhantomBase || (!IsServerPhantom(a_e.netId, a_e.base) && !a_e.serverHolds)) {
			return false;
		}
		// (OnInit is the engine's own making of the script object; the phantom's script has none)
		constexpr std::string_view kInit = "oninit";
		bool init = a_e.event.size() == kInit.size();
		for (std::size_t i = 0; init && i < kInit.size(); ++i) {
			init = std::tolower(static_cast<unsigned char>(a_e.event[i])) == kInit[i];
		}
		return !init;
	}
}
