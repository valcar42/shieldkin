#pragma once
// (r888, 12-20; docs/design/object-scripts.md section 4; default-deny row 2) Engine-free: whether this game's Papyrus VM drops an engine
// event it was about to send to a reference's own scripts, because the server runs that event for the party (sk-papyrus host.rs
// `cell_load_except`: OnLoad, OnCellAttach, OnCellLoad of every scripted placed reference in a cell the party's games load, its calls
// sent to every game). Run by tools/test/test_assault_rules.py client/test/setup_rules_test.cpp.
#include <cctype>
#include <cstdint>
#include <string_view>

namespace shieldkin::setup
{
	// The cell-setup events the server runs (the ones the client may drop). OnInit is not one: the server runs a reference's OnInit at its
	// first instance and drops its commands (model.rs `instance_created`), so the game keeps its own.
	inline bool IsSetupEvent(std::string_view a_event)
	{
		constexpr std::string_view kEvents[] = { "OnLoad", "OnCellAttach", "OnCellLoad" };
		for (const auto e : kEvents) {
			if (e.size() != a_event.size()) {
				continue;
			}
			bool same = true;
			for (std::size_t i = 0; i < e.size() && same; ++i) {
				same = std::tolower(static_cast<unsigned char>(e[i])) == std::tolower(static_cast<unsigned char>(a_event[i]));
			}
			if (same) {
				return true;
			}
		}
		return false;
	}

	// (r978) The scripts that extend TrapBase and set their own copy up in OnLoad, OnCellAttach or OnCellLoad (the masters' .pex;
	// tools/re/test_origin.py checks the table against them): a trap, not its trigger (TrapTriggerBase).
	inline constexpr const char* kTraps[] = { "BatteringTrap", "BladeTrap", "DartTrap", "DLC1ArkngthamzBallista", "DLC1TrapCrossbow", "DLC1TrapSpotlight",
		"DLC2TrapApoTentacle", "MaceTrap", "MagicTrap", "MovingTrap", "PhysicsTrap", "SpearTrap", "SwingingWallTrap", "TrapDweBallista", "TrapDweFlamePillar",
		"TrapDwePiston", "TrapDweThresher", "TrapFlamethrower", "TrapGenericEffectHazard", "TrapNorPlatform", "TrapSwingingWall" };

	// The masters the server's world data holds (world.txt's O lines: Skyrim, Update, Dawnguard, HearthFires, Dragonborn, SkyrimVR):
	// a reference of another plugin, or one made at run time (0xFF), is not the server's to run.
	inline constexpr std::uint32_t kServerMasters = 0x06000000u;
	inline constexpr std::uint32_t kPlayerRef = 0x14u;

	// (r954, 12-22) How many "not run here" lines are said: kSaidPerLoad for each load, not for the session. A load's setup events come in a
	// burst; one after kSaidQuiet s of none is a new load. Build 458's setup-scripts-server (batch-1222-1107): the inn's two loads used
	// the session's 300 before the scene began, so the barrow's dropped events, the ones judged, left no line in any game.
	struct SaidBudget
	{
		static constexpr int    kSaidPerLoad = 300;
		static constexpr double kSaidQuiet = 5.0;
		int                     said{};
		double                  last{ -1e9 };

		bool Say(double a_now)
		{
			if (a_now - last > kSaidQuiet) {
				said = 0;
			}
			last = a_now;
			return said++ < kSaidPerLoad;
		}
	};

	struct SetupEvent
	{
		bool             gate{};        // [Experimental] OwnSetupScriptsStop
		bool             serverRuns{};  // the server runs this game's story now (quests::ServerRuns)
		bool             serverSaid{};  // the server said it runs the cell setup (`shieldkin.setup runs 1`)
		bool             reference{};   // the handle is a placed reference's own (an object reference or an actor), not an alias's or a quest's
		std::uint32_t    serverForm{};  // the reference, server numbering (0: not mapped)
		std::string_view event{};
		bool             face{};        // (r975) a puzzle pillar's or ring's: its OnCellLoad is what gives this game's script the face it shows
		bool             trap{};        // (r978) a trap's own script (kTraps), and [Experimental] OwnTrapSetup is on: see DropOwnSetup
	};

	// Drop the event here (the server's run of it reaches this game as its calls)?
	inline bool DropOwnSetup(const SetupEvent& a_e)
	{
		if (!a_e.gate || !a_e.serverRuns || !a_e.serverSaid || !a_e.reference) {
			return false;
		}
		if (a_e.serverForm == 0 || a_e.serverForm == kPlayerRef || a_e.serverForm >= kServerMasters) {
			return false;
		}
		// (r975, 12-23) A pillar's (defaultPuzzlePillarScript) and a ring's (HallofStoriesDiskScript) setup only puts its script in the state
		// of its placed face; no command carries a script's state. Dropped, the script was in no face for good: Doors.cpp read it as turning
		// for ever and never showed the server's face (batch-1222-2331, probe-r938-pillar-state-pipe: "000AA8CB is turning" from the first line).
		if (a_e.face) {
			return false;
		}
		// (r978, 12-23) A trap runs in every game when the server orders its springing (docs/design/traps.md rule 4), from that game's own copy of
		// its script: DartTrap and TrapFlamethrower fire only while their `isLoaded` is true, which only their own OnCellAttach / OnLoad sets
		// (the default is false); the swinging wall and the ram find their hit volume there. No command carries a script's variable: dropped,
		// by the scripts' own code no game's darts or flames fire. A trap's TRIGGER is not one: it is armed (state Inactive) as it is made.
		if (a_e.trap) {
			return false;
		}
		return IsSetupEvent(a_e.event);
	}

	// (r974, 12-23; docs/design/object-scripts.md section 6) A placed activator's OnActivate the server runs alone (server-rs ownuse.rs, its
	// `shieldkin.trig use` list): dropped here too, so our own press runs the script once, on the server. Not dropped: the activation the
	// server told this game to make (a rotor's face, Arbitration.cpp ActivateAsTold), whose script is how the face is shown.
	struct UseEvent
	{
		bool             gate{};        // [Experimental] OwnUseScriptsStop
		bool             serverRuns{};  // the server runs this game's story now (quests::ServerRuns)
		bool             listed{};      // the server named it, and its list is whole
		bool             reference{};   // the handle is a placed reference's own, not an alias's
		bool             told{};        // this activation is one the server told
		std::string_view event{};
	};

	inline bool IsUseEvent(std::string_view a_event)
	{
		constexpr std::string_view kUse = "onactivate";
		if (a_event.size() != kUse.size()) {
			return false;
		}
		for (std::size_t i = 0; i < kUse.size(); ++i) {
			if (std::tolower(static_cast<unsigned char>(a_event[i])) != kUse[i]) {
				return false;
			}
		}
		return true;
	}

	inline bool DropOwnUse(const UseEvent& a_e)
	{
		return a_e.gate && a_e.serverRuns && a_e.listed && a_e.reference && !a_e.told && IsUseEvent(a_e.event);
	}

	// (r975, 12-23; docs/design/object-scripts.md section 7) The other events the server runs alone for the references it names, a family each
	// (server-rs ownevents.rs `Family`: its `shieldkin.trig ev-<family>` lists): a death, a fight's start and end, a destructible's stage, a
	// placed book's read, a cell's unload, a hit on an actor. Our own engine raises the same event on this game's copy; it is dropped, so the handler runs once.
	inline constexpr std::string_view kFamilies[] = { "death", "combat", "dest", "read", "unload", "hit" };
	inline constexpr int              kFamilyCount = 6;

	inline bool SameEvent(std::string_view a_event, std::string_view a_lower)
	{
		if (a_event.size() != a_lower.size()) {
			return false;
		}
		for (std::size_t i = 0; i < a_lower.size(); ++i) {
			if (std::tolower(static_cast<unsigned char>(a_event[i])) != a_lower[i]) {
				return false;
			}
		}
		return true;
	}

	// The family of a script event, an index of kFamilies; -1: none.
	inline int FamilyOf(std::string_view a_event)
	{
		constexpr struct { std::string_view event; int family; } kEvents[] = { { "ondeath", 0 }, { "ondying", 0 }, { "oncombatstatechanged", 1 },
			{ "ondestructionstagechanged", 2 }, { "onread", 3 }, { "onunload", 4 }, { "oncelldetach", 4 }, { "onhit", 5 } };
		for (const auto& e : kEvents) {
			if (SameEvent(a_event, e.event)) {
				return e.family;
			}
		}
		return -1;
	}

	// The family a message of the server's names ("ev-death"); -1: none this game knows.
	inline int FamilyOfName(std::string_view a_name)
	{
		if (!a_name.starts_with("ev-")) {
			return -1;
		}
		for (int i = 0; i < kFamilyCount; ++i) {
			if (a_name.substr(3) == kFamilies[i]) {
				return i;
			}
		}
		return -1;
	}

	struct OwnEvent
	{
		bool             gate{};        // [Experimental] OwnEventScriptsStop
		bool             serverRuns{};  // the server runs this game's story now (quests::ServerRuns)
		bool             listed{};      // the server named it in the event's family, and that list is whole
		bool             reference{};   // the handle is a placed reference's own (an object or an actor), not an alias's
		std::string_view event{};
	};

	inline bool DropOwnEvent(const OwnEvent& a_e)
	{
		return a_e.gate && a_e.serverRuns && a_e.listed && a_e.reference && FamilyOf(a_e.event) >= 0;
	}

	// (r1082, 12-27; server ownevents.rs `graph_hold`, its `shieldkin.trig graph` list) an event of a placed thing's own behaviour graph, for a
	// thing whose script sets a quest's stage from one. The server plays the thing's graph and runs the script (its stage, knock and sounds reach
	// every game), and this game's graph plays the same clip to show it, so our own engine raised the event on our copy as well: build 472, Helgen's
	// tower wall 0006CF54, `Begin`, dragonTowerWallScript set MQ101DragonAttack 103 in all three games with the server at 50.
	struct GraphEvent
	{
		bool             gate{};        // [Experimental] OwnGraphEventsStop
		bool             serverRuns{};  // the server runs this game's story now (quests::ServerRuns)
		bool             listed{};      // the server named it, and that list is whole
		bool             reference{};   // the handle is a placed reference's own (an object or an actor), not an alias's
		std::string_view event{};
	};

	inline bool IsGraphEvent(std::string_view a_event)
	{
		return SameEvent(a_event, "onanimationevent");
	}

	inline bool DropOwnGraph(const GraphEvent& a_e)
	{
		return a_e.gate && a_e.serverRuns && a_e.listed && a_e.reference && IsGraphEvent(a_e.event);
	}

	// How long a told activation waits for its OnActivate: the VM is sent it within the call or, with the VM held, soon after.
	inline constexpr double kToldFor = 5.0;
}
