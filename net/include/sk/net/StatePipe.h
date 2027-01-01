#pragma once

// The state-change pipeline (docs/design/state-pipeline.md): one path for every world state change, whatever caused it.
//
//   capture      an engine event (TESOpenCloseEvent, TESDeathEvent, TESLockChangedEvent, ...) in any game, for any causer: our player,
//                another player's body, an NPC this game simulates, an NPC it only replicates, a script, physics.
//   attribution  ONE rule (Attribute): the game that simulates the causer reports it. Our player: us. An actor: the game that runs its AI
//                (a replica never reports). No causer (a script, physics, a cell's own reset): every game that sees it (no cell owner, no
//                host: the server takes the first as a witness and logs a split as a likely bug). A state class whose subject is an actor
//                (death, furniture, equip) is attributed to the actor itself: the game that simulates the victim reports the death.
//   authority    the server orders every change (one sequence, `sseq`), keeps the latest per (class, subject) in its ledger, applies the
//                class's merge rule (latest, with a cause hold; monotonic; grant) and tells every game, the sender included.
//   mirror       each game applies the server's sets in sseq order; its own change is shown at once (optimistic, for the classes whose
//                undo is exact) and settled by the server's echo (kept), a deny (undone to the ledger) or silence (undone after kTimeout).
//                While its own change is in flight, others' sets for that subject wait: the game never shows a state the server did not
//                end on. A replayed ledger (join, rejoin, a restarted server) overrides the local save: ledger > story authority > save.
//
// Wire (ModEvent namespace kNs; every field a space-separated token, hex for forms):
//   game -> server  chg   "<class> <subject> <value> <cause> <causer> <space> <cell> <oseq>"
//   server -> all   set   "<class> <subject> <value> <cause> <causer> <by> <oseq> <sseq> <epoch>"
//   server -> one   deny  "<class> <subject> <oseq> <why>"          (then a `set` of the ledger's value, if it has one)
//   server -> all   unset "<class> <subject> <sseq> <epoch> <why>"   (a retraction: a cell reset, a realm expiry, a despawn)
//   server -> one   ready "<epoch> <sseq>"                           (after the join replay: this game's ledger is complete)
//   game -> server  reset "<cell> <space>"                           (the engine reset a cell here; every game that sees it says so)
//   game -> server  near  "<cell> <space>"                           (we attached the cell: tell us its facts again)
//   game -> server  dig   "<epoch> <ack> <mask> <cell>:<n>:<hash> .." (our ack, and a digest of what we show per attached cell: below)
//   server -> one   dq    "<cell> <class>:<subject> ..."             (your digest of that cell differs from the ledger: what do you show?)
//   game -> server  dv    "<cell> <class>:<subject>=<shown>/<mirror> .." (the answer)
// chg and set take an optional trailing token `<scope>` (hex; absent = 0): the fact's sync scope (Scope below). Scope 0 is the shared
// world of the campaign (or the realm); a nonzero scope is one owner's private copy (a character's own state, or a home instance:
// docs/design/housing.md). The ledger keys facts by (scope, class, subject), and a game applies only the scopes it is in.
// Delivery kind: fact (reliable; ledgered; replayed on join and resume; re-applied when the subject loads).
//
// Engine-free: the client (client/src/StatePipe.cpp), the headless netbot (tools/netbot, --state) and the tests (net/tests/statepipe_test.cpp)
// share it, so the matrix tests the code the game runs.

#include "sk/net/Delivery.h"

#include <algorithm>
#include <array>
#include <charconv>
#include <cstdint>
#include <cstdio>
#include <map>
#include <optional>
#include <string>
#include <string_view>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>

namespace sk::net::state
{
	inline constexpr std::string_view kNs = "shieldkin.state";

	// ---- classes -------------------------------------------------------------------------------------------------------------
	enum class Cls : std::uint8_t
	{
		kDoor,    // open/shut of a hinged (non-load) door: 1 open, 0 shut
		kLock,    // locked: 1, unlocked: 0 (doors and containers)
		kDeath,   // dead: 1 (alive again, 0, only by a script, a reset or the story)
		kEnable,  // enabled: 1, disabled: 0
		kAct2,    // a two-state activator (portcullis, gate, bridge): 1 open
		kCont,    // (grant) a quest item gone from a shared container: subject the quest item's form, value the container (arbitration's `taken`)
		kItem,    // (grant) a loose item another player took: 1 (arbitration's `taken`)
		kFurn,    // an actor's furniture: the furniture's form, 0 standing
		kEquip,   // an NPC's right hand: the weapon or spell it holds (0 empty)
		kRotor,   // a puzzle pillar's or claw ring's face, a scripted portcullis or door bar (1 down / 2 up): the script state's number
		kSolved,  // a claw door keyhole solved: 1
		kHostile, // an NPC angered by a crime (theft, assault, trespass) is hostile to the thief only: 1, calm again: 0; causer the thief's player id
		kTarget,  // an NPC's combat target (its owner's): kPlayerTarget | player id, an NPC's form, 0 none (StatePipeCombat)
		kBounty,  // a player's crime state with a crime faction (subject the faction; PackBounty), in their own character scope (any crime)
		kTrap,    // a trap's springings (docs/design/traps.md): subject the trap's root (its trigger's first activate child), value the count of
		          // springings; a report names the one it saw (mirror + 1), the server takes the first once and every game then runs the
		          // trigger's activation (StatePipeTraps). Never optimistic: a game's engine does not spring a trap on its own.
		kLvl,     // (mq-run round 130) a placed leveled actor's pick: subject the placed reference, value the NPC_ the server rolled from its list once
		          // for the campaign (server-rs leveledpick.rs). The server's only: never reported by a game (statepipe.rs AUTHORITY_ONLY refuses one).
		kDest,    // (mq-run round 247) a destructible reference's destruction stage (a spider web, a barricade): 0 whole, n its n-th stage. Only goes
		          // forward (statepipe.rs Merge::Forward): a game reports the stage its own player's blow reached, the server takes each advance
		          // once and every game applies it (client StatePipe.cpp `dest`, always since r721); OnDestructionStageChanged runs on the server only.
		kHead,    // (mq-run round 270) an actor's head off: 1 (the server's decapitation: a clip's `Decapitate`, server-rs killmoves.rs / execution.rs).
		          // The server's only (statepipe.rs AUTHORITY_ONLY); every game applies it by the engine's Actor::Decapitate once its 3D is loaded
		          // (client StatePipe.cpp `head`, [Experimental] HeadFacts), again after each new load of the actor's 3D.
		kMark,    // (mq-run round 276) a map marker the party discovered: 1 (on the map, can fast travel). Subject the marker reference. Only grows:
		          // a game reports its own player's discovery, the server checks it (a real marker, the player near it: travel.rs mark_check) and
		          // seeds the campaign's start and the story's AddToMap(true) itself; every game applies it by ObjectReference.AddToMap(true)
		          // (client StatePipe.cpp `mark`, [Experimental] PartyMarks). docs/design/party-travel.md "The party's map".
		kUse,     // (mq-run round 292) a party member used this activator: 1. Subject an activator whose script acts only for the local player
		          // (tools/linux/use_facts.json, sk/net/UseFacts.h): one player's pull changes only that player's game. Only grows: a game
		          // reports its own player's activation (cause p), the server checks it (the table, the world data, the player within USE_NEAR:
		          // statepipe.rs use_check); every other game activates it once as its own player once its 3D is loaded (client StatePipe.cpp
		          // `use`, [Experimental] ActivatorFacts). docs/design/shared-world.md "Use".
		kRide,    // (mq-run round 392) a player's seat on MQ101's cart ride: subject kCharacter | the player's session id, value its party slot
		          // (1-based: the host is 1) while it rides, 0 when it does not (server-rs rideseats.rs). The server's only (statepipe.rs
		          // AUTHORITY_ONLY): never reported by a game. Nothing is applied on arrival: the mirror holds it and the ride's code reads it
		          // each frame (client RideSeatRules.h; Quests.cpp HoldSeat for our own player, Avatars.cpp for the others' bodies).
		kAnim,    // (r565/r567) the open/close state a server script left on an object by its animation alone (Ustengrav's sprint gates): value
		          // pair << 1 | open (server-rs storyfacts.rs ANIM_PAIRS; kAnimPairs below). The server's only (statepipe.rs AUTHORITY_ONLY):
		          // never reported by a game. Applied by ObjectReference.PlayAnimation of the pair's event once its 3D is loaded (client
		          // StatePipe.cpp `animfact`, [Experimental] AnimFacts). Not digested (no game reads a graph's state back).
		kSeatMk,  // (r1032) which marker of its furniture an actor is on: value (the furniture's low 24 bits << 5) | the marker, 0 none
		          // (server-rs seatmarkers.rs `encode`). The server's only (AUTHORITY_ONLY). Nothing is applied on arrival: the mirror holds
		          // it and the seat's entry reads it (client PuppetSeat.h `MarkerWord`, [Experimental] SeatMarkerFromServer). Not digested.
		kCount
	};

	enum class Merge : std::uint8_t
	{
		kLatest,     // the later in the server's order wins, but a lower-ranked cause cannot undo a higher one within `hold` s
		kMonotonic,  // 0 -> 1 by anyone who may report it; 1 -> 0 only by a script, a reset or the story
		kGrant,      // items and the story: wait for the server's grant (interaction-arbitration.md); never optimistic
		kSpring,     // a trap: a count of springings; the first report of the next one is taken once (statepipe.rs Merge::Spring)
		kForward     // a destructible's stage: only forward; a report at or below the ledger's is a duplicate (statepipe.rs Merge::Forward)
	};

	enum class Who : std::uint8_t
	{
		kCauser,  // the actor that caused it (the door's opener)
		kSubject  // the actor it happened to (the one who died, sat, equipped)
	};

	struct ClassInfo
	{
		std::string_view       name;
		delivery::Kind         kind;
		Merge                  merge;
		Who                    who;
		bool                   optimistic;  // shown at once by the reporter, undone if the server disagrees
		double                 hold;        // kLatest: seconds a higher-ranked cause's change cannot be undone by a lower one
		bool                   built;       // captured and applied by the pipeline in this build (the others: designed, still on their old paths)
	};

	inline constexpr std::array<ClassInfo, static_cast<std::size_t>(Cls::kCount)> kClasses{ {
		{ "door", delivery::Kind::kFact, Merge::kLatest, Who::kCauser, true, 20.0, true },
		{ "lock", delivery::Kind::kFact, Merge::kLatest, Who::kCauser, true, 20.0, true },
		{ "death", delivery::Kind::kFact, Merge::kMonotonic, Who::kSubject, false, 0.0, true },
		{ "enable", delivery::Kind::kFact, Merge::kLatest, Who::kCauser, true, 0.0, true },
		{ "act2", delivery::Kind::kFact, Merge::kLatest, Who::kCauser, true, 20.0, true },
		{ "cont", delivery::Kind::kFact, Merge::kGrant, Who::kCauser, false, 0.0, true },
		{ "item", delivery::Kind::kFact, Merge::kGrant, Who::kCauser, false, 0.0, true },
		{ "furn", delivery::Kind::kFact, Merge::kLatest, Who::kSubject, false, 0.0, true },
		{ "equip", delivery::Kind::kFact, Merge::kLatest, Who::kSubject, false, 0.0, true },
		{ "rotor", delivery::Kind::kFact, Merge::kLatest, Who::kCauser, true, 20.0, true },
		{ "solved", delivery::Kind::kFact, Merge::kMonotonic, Who::kCauser, false, 0.0, true },
		{ "hostile", delivery::Kind::kFact, Merge::kLatest, Who::kSubject, false, 0.0, true },
		{ "target", delivery::Kind::kFact, Merge::kLatest, Who::kSubject, false, 0.0, true },
		{ "bounty", delivery::Kind::kFact, Merge::kLatest, Who::kCauser, false, 0.0, true },
		{ "trap", delivery::Kind::kFact, Merge::kSpring, Who::kCauser, false, 0.0, true },
		{ "lvl", delivery::Kind::kFact, Merge::kLatest, Who::kSubject, false, 0.0, true },
		{ "dest", delivery::Kind::kFact, Merge::kForward, Who::kCauser, true, 0.0, true },
		{ "head", delivery::Kind::kFact, Merge::kMonotonic, Who::kSubject, false, 0.0, true },
		{ "mark", delivery::Kind::kFact, Merge::kMonotonic, Who::kCauser, false, 0.0, true },
		{ "use", delivery::Kind::kFact, Merge::kMonotonic, Who::kCauser, false, 0.0, true },
		{ "ride", delivery::Kind::kFact, Merge::kLatest, Who::kSubject, false, 0.0, true },
		{ "anim", delivery::Kind::kFact, Merge::kLatest, Who::kSubject, false, 0.0, true },
		{ "seatmk", delivery::Kind::kFact, Merge::kLatest, Who::kSubject, false, 0.0, true },
	} };
	// the class index is the digest mask's bit and statepipe.rs CLASSES' position (its r292_ test asserts 19 there too)
	static_assert(static_cast<std::size_t>(Cls::kUse) == 19 && kClasses[19].name == "use", "state class 19 is `use` (statepipe.rs CLASSES)");
	static_assert(static_cast<std::size_t>(Cls::kRide) == 20 && kClasses[20].name == "ride", "state class 20 is `ride` (statepipe.rs CLASSES, rideseats.rs)");
	static_assert(static_cast<std::size_t>(Cls::kAnim) == 21 && kClasses[21].name == "anim", "state class 21 is `anim` (statepipe.rs CLASSES, storyfacts.rs)");
	static_assert(static_cast<std::size_t>(Cls::kSeatMk) == 22 && kClasses[22].name == "seatmk", "state class 22 is `seatmk` (statepipe.rs CLASSES, seatmarkers.rs)");
	// (r565) storyfacts.rs ANIM_PAIRS: the animation event a game plays for an `anim` value (pair << 1 | open)
	inline constexpr std::array<std::pair<std::string_view, std::string_view>, 3> kAnimPairs{ { { "open", "close" }, { "snapopen", "snapclosed" }, { "rotateopen", "rotateclosed" } } };
	inline std::optional<std::string_view> AnimEvent(std::int32_t a_v)
	{
		if (a_v < 0 || static_cast<std::size_t>(a_v >> 1) >= kAnimPairs.size()) {
			return std::nullopt;
		}
		const auto& pr = kAnimPairs[static_cast<std::size_t>(a_v >> 1)];
		return (a_v & 1) ? pr.first : pr.second;
	}

	// ---- sync scope -------------------------------------------------------------------------------------------------------------
	// Every fact has one. 0: the shared world (the campaign's, or the realm's): every game in it applies it. Otherwise the scope's id
	// names whose copy it is: kCharacter | a character id (state that travels with the character: their own stash), kInstance | an
	// owner's player id (a home instance: the owner's copy of a cell; a guest in it sees it read-only). A game chooses its scope per
	// cell when the cell loads (housing.md: at the house door); this build uses only 0. Party houses are scope 0 (campaign): every
	// member is an equal owner of their doors, containers, upgrades and decorations.
	inline constexpr std::uint32_t kShared = 0;
	inline constexpr std::uint32_t kCharacter = 0x40000000u;
	inline constexpr std::uint32_t kInstance = 0x80000000u;
	// A party's own facts in the Realm: kParty | the party's id. A game in a party applies its party's scope as well as the shared world.
	// (Crime hostility does not use it: an angered NPC is hostile to the thief alone, a shared fact naming the thief.)
	inline constexpr std::uint32_t kParty = 0x20000000u;
	// kTarget's value for a player (their game's player, their body in the others): kPlayerTarget | player id (no load-order form has index 7F)
	inline constexpr std::uint32_t kPlayerTarget = 0x7F000000u;

	// ---- the bounty fact (docs/design/mq-run.md "The bounty fact") -------------------------------------------------------------------
	// A player's crime state with one crime faction is the campaign's: a kBounty fact (subject the faction) in the player's own character
	// scope (kCharacter | its session id here; the server keys it by the character, so it is the same character's after a relaunch).
	// Raised by any crime (theft, assault, trespass, murder), whatever the gates; cleared by a fine paid, jail, a yield. Each game reports
	// only its own player's; NPC anger stays a separate fact naming the thief. The value packs the faction's three numbers:
	// bits 0-14 the non-violent gold, 15-29 the violent gold (each at most kBountyMax), bit 30 player-enemy.
	struct Bounty
	{
		std::uint32_t nonViolent{ 0 };
		std::uint32_t violent{ 0 };
		bool          enemy{ false };
		bool          operator==(const Bounty&) const = default;
		[[nodiscard]] bool None() const { return !nonViolent && !violent && !enemy; }
	};
	inline constexpr std::uint32_t kBountyMax = 0x7FFF;
	inline std::int32_t PackBounty(const Bounty& a_b)
	{
		return static_cast<std::int32_t>((std::min)(a_b.nonViolent, kBountyMax) | ((std::min)(a_b.violent, kBountyMax) << 15) | (a_b.enemy ? 1u << 30 : 0u));
	}
	inline Bounty UnpackBounty(std::int32_t a_v)
	{
		const auto u = static_cast<std::uint32_t>(a_v);
		return { u & kBountyMax, (u >> 15) & kBountyMax, ((u >> 30) & 1u) != 0 };
	}

	// One game's watch over its own player's crime state, faction by faction. `Seen` is fed the engine's state (a poll); it returns the
	// value to report when that differs from what this game last reported or was made to show (the baseline). The state a save brought is
	// the baseline at a load (`Loaded`), not a report: the campaign's ledger decides it (`Conform`, once the ledger is here). What this game
	// was just told to show is quiet for kQuiet s (its queued Papyrus calls land a frame or more later).
	class BountyWatch
	{
	public:
		static constexpr double kQuiet = 3.0;

		// A load: the save's crime state per faction becomes the baseline; a conform is owed once the ledger is live.
		void Loaded(const std::unordered_map<std::uint32_t, Bounty>& a_save)
		{
			_base.clear(), _quiet.clear(), _save.clear(), _reassert.clear();
			for (const auto& [f, b] : a_save) {
				_base[f] = PackBounty(b);
				_save[f] = PackBounty(b);
			}
			_conformOwed = true;
		}
		[[nodiscard]] bool ConformOwed() const { return _conformOwed; }
		// (mq-run round 162, [Experimental] BountyRerunConform) a new run of the server (its epoch changed): the last conform may have used the
		// old run's ledger (a gym fresh start's load raced the restart: the host loaded still holding the old run as live, its conform put
		// melee-orgnar's Whiterun 40/40 back, and the pristine run never had it: `kept, a crime of this session` beside the dragon). What this
		// game shows stays the baseline; the conform is owed again, against the new run's ledger once it is replayed here.
		void NewRun() { _conformOwed = true; }
		// The conform after a load: every faction the save or the campaign names becomes the campaign's (a fact, or none). `ledger(f)` gives
		// the campaign's packed value for f, if any; `campaign` the factions it holds facts for. Returns (faction, state to show) to apply.
		template <class L>
		std::vector<std::pair<std::uint32_t, Bounty>> Conform(const std::vector<std::uint32_t>& a_campaign, L&& a_ledger, double a_now)
		{
			return Conform(a_campaign, a_ledger, [](std::uint32_t) { return false; }, a_now);
		}
		// The same, leaving alone a faction `inFlight(f)`: our own change of it the server has not acked yet (a crime while the server was
		// away, re-sent to the new run: it is the campaign's fact on its way, never wiped by a ledger that has not heard it yet).
		template <class L, class P>
		std::vector<std::pair<std::uint32_t, Bounty>> Conform(const std::vector<std::uint32_t>& a_campaign, L&& a_ledger, P&& a_inFlight, double a_now)
		{
			_conformOwed = false;
			std::unordered_set<std::uint32_t> fs(a_campaign.begin(), a_campaign.end());
			for (const auto& [f, v] : _base) {
				fs.insert(f);
			}
			std::vector<std::pair<std::uint32_t, Bounty>> out;
			for (auto f : fs) {
				if (a_inFlight(f)) {
					continue;
				}
				const std::optional<std::int32_t> l = a_ledger(f);
				const Bounty                      want = l ? UnpackBounty(*l) : Bounty{};
				const auto                        it = _base.find(f);
				if ((it == _base.end() ? 0 : it->second) != PackBounty(want)) {
					out.emplace_back(f, want);
				}
				Shown(f, want, a_now);
			}
			std::sort(out.begin(), out.end(), [](const auto& a, const auto& b) { return a.first < b.first; });
			return out;
		}
		// This game was made to show `a_b` (a campaign fact arrived, a conform): the new baseline, quiet a moment.
		void Shown(std::uint32_t a_faction, const Bounty& a_b, double a_now)
		{
			_base[a_faction] = PackBounty(a_b);
			_quiet[a_faction] = a_now + kQuiet;
		}
		// The engine's state now: the packed value to report, or nothing (unchanged, quiet, or a conform still owed).
		std::optional<std::int32_t> Seen(std::uint32_t a_faction, const Bounty& a_b, double a_now)
		{
			if (_conformOwed) {
				return std::nullopt;
			}
			if (const auto q = _quiet.find(a_faction); q != _quiet.end() && a_now < q->second) {
				return std::nullopt;
			}
			const auto v = PackBounty(a_b);
			auto       it = _base.find(a_faction);
			if ((it == _base.end() ? 0 : it->second) == v) {
				return std::nullopt;
			}
			// (mq-run round 56, the leg-9 crash's guard 1) the save's own crime state back after the conform made it the campaign's (a
			// conform's Papyrus calls that did not take, or the engine putting the save's value back) is not a crime of this session: it is
			// never told as the campaign's fact (Freya's save's Whiterun 1050 became `set #3 bounty 000267EA`, and a guard came to arrest
			// her in a game where he was a replica). The caller shows the campaign's state again (TakeReassert). Off: saveGuard false.
			if (const auto sv = _save.find(a_faction); saveGuard && sv != _save.end() && sv->second == v && v != 0) {
				_reassert.push_back(a_faction);
				_quiet[a_faction] = a_now + kQuiet;
				return std::nullopt;
			}
			_save.erase(a_faction);  // (a value of this session's: from here every change is ours)
			_base[a_faction] = v;
			return v;
		}
		// The factions whose save's crime state came back after the conform (Seen): to be shown as the campaign's again (its baseline).
		std::vector<std::pair<std::uint32_t, Bounty>> TakeReassert()
		{
			std::vector<std::pair<std::uint32_t, Bounty>> out;
			for (auto f : _reassert) {
				const auto it = _base.find(f);
				out.emplace_back(f, UnpackBounty(it == _base.end() ? 0 : it->second));
			}
			_reassert.clear();
			return out;
		}
		bool saveGuard{ true };
		// The factions to poll besides any with gold or the enemy flag now: every one with a non-zero baseline (so a drop to none is seen).
		template <class F>
		void ForEachWatched(F&& a_f) const
		{
			for (const auto& [f, v] : _base) {
				if (v) {
					a_f(f);
				}
			}
		}

	private:
		std::unordered_map<std::uint32_t, std::int32_t> _base;
		std::unordered_map<std::uint32_t, double>       _quiet;
		std::unordered_map<std::uint32_t, std::int32_t> _save;      // (the save's crime state per faction, until a value of this session's)
		std::vector<std::uint32_t>                      _reassert;  // (Seen: the save's state came back over the campaign's)
		bool                                            _conformOwed{ false };
	};

	inline const ClassInfo& Info(Cls a_c) { return kClasses[static_cast<std::size_t>(a_c)]; }
	inline std::optional<Cls> ParseCls(std::string_view a_s)
	{
		for (std::size_t i = 0; i < kClasses.size(); ++i) {
			if (kClasses[i].name == a_s) {
				return static_cast<Cls>(i);
			}
		}
		return std::nullopt;
	}

	// ---- causes and attribution --------------------------------------------------------------------------------------------------
	enum class Cause : char
	{
		kPlayer = 'p',     // a player's own act (reported by that player's game)
		kNpc = 'n',        // an actor whose AI runs in the reporting game
		kScript = 's',     // no causer: a script, physics, the engine (reported by the subject's cell owner)
		kReset = 'r',      // the engine reset the subject's cell (cell owner)
		kAuthority = 'a'   // the server or the story authority (never sent by a game as a chg)
	};
	inline int Rank(Cause a_c)
	{
		switch (a_c) {
		case Cause::kAuthority:
			return 3;
		case Cause::kPlayer:
		case Cause::kScript:
		case Cause::kReset:
			return 2;
		default:
			return 1;  // an NPC's doing never undoes a player's within the hold
		}
	}

	enum class CauserKind : std::uint8_t
	{
		kNone,      // no causer (a script, physics, the engine)
		kMyPlayer,  // this game's player
		kAvatar,    // another player's body in this game
		kActor      // an NPC or creature
	};
	struct Causer
	{
		CauserKind    kind{ CauserKind::kNone };
		bool          simulatedHere{ false };  // kActor: its AI runs in this game (owner, or nobody else simulates it); false: a replica
		std::uint32_t form{ 0 };
	};

	struct Attribution
	{
		bool        report{ false };
		Cause       cause{ Cause::kScript };
		const char* why{ "" };
	};
	// THE rule. `causer` is who did it (the door's opener, the killer; kNone: a script, physics). For a class that happens TO an actor
	// (Info(c).who == kSubject: death, furniture, equip) the game that simulates that actor reports it too (`subjectHere`), so a death is
	// told by the victim's simulator whatever killed it, and also by the game whose player or NPC did it, or which ran the script (a
	// scripted Kill on an actor that is only a replica there): the server's merge makes the extra reports duplicates.
	// No causer: EVERY game that sees it reports it (2026-11-07: there is no cell owner and no host; every game is a guest of the server).
	// The server takes the first as a provisional witness, confirmed by a second game or by nobody disagreeing; a game that saw another
	// value is a split, logged as a likely bug (statepipe.rs WITNESS_WINDOW).
	inline Attribution Attribute(Cls a_c, const Causer& a_causer, bool a_subjectHere = false)
	{
		if (Info(a_c).who == Who::kSubject && a_subjectHere) {
			return { true, Cause::kNpc, "the actor it happened to is simulated here" };
		}
		switch (a_causer.kind) {
		case CauserKind::kMyPlayer:
			return { true, Cause::kPlayer, "our player" };
		case CauserKind::kAvatar:
			return { false, Cause::kPlayer, "another player's body: their game tells" };
		case CauserKind::kActor:
			if (!a_causer.simulatedHere) {
				return { false, Cause::kNpc, "a replica here: its owner's game tells" };
			}
			return { true, Cause::kNpc, "an actor this game simulates" };
		default:
			return { true, Cause::kScript, "no causer: every game that sees it witnesses it" };
		}
	}
	// A door or lock changed here by an NPC that is only a replica here (its AI runs in another game or on the server) is not told, and it is
	// not the world's either: the replica's own engine did it (its package came back for a moment and walked it through its own door). Its
	// owner tells if its AI really did it; otherwise this game alone shows it. The ledger's value is put back after kDriftGrace, as for a
	// server NPC's seat or hand (gym batch-1108-1403 lockpick-novice: Delphine's replica in Bjorn's game unlocked and opened 000E3A79; the
	// others kept it locked, Bjorn's pilot took the open door for done and the scene failed in the other two games). Only with a ledger value:
	// with none, the old value is not known here, and a guessed one told as a causer-less witness could undo the owner's real change.
	inline bool ReplicaDrift(Cls a_c, const Causer& a_causer)
	{
		return (a_c == Cls::kDoor || a_c == Cls::kLock) && a_causer.kind == CauserKind::kActor && !a_causer.simulatedHere;
	}
	// (r843, 12-18, [Experimental] BodyDoorPutBack) The same for another player's BODY here. This game's engine walks that body, and walked into a shut
	// door it opens it (TESObjectDOOR::Activate with the body as the activator), though its player never touched the door. Attribute says "their
	// game tells", their game has nothing to tell, and nothing put it back: High Hrothgar's sprint gate 0003FAFB stood open in the host's game
	// alone for 280 s, to the end of the run (batch-1218-1726/f86f7106), Helgen's tower door 0010757B in Bjorn's for 47 s (batch-1218-1250/
	// 064698a9). A real use by that player is told by their game and is in the ledger well inside the grace: the put-back then shows that.
	inline bool BodyDrift(Cls a_c, const Causer& a_causer)
	{
		return (a_c == Cls::kDoor || a_c == Cls::kLock) && a_causer.kind == CauserKind::kAvatar;
	}
	inline bool PuppetDrift(Cls a_c, const Causer& a_causer, bool a_bodies) { return ReplicaDrift(a_c, a_causer) || (a_bodies && BodyDrift(a_c, a_causer)); }
	// (r843, 12-18, [Experimental] BodyUsesNoDoor) The cause itself: a door's engine Activate is refused when another player's body is the
	// activator. What that player does to a door comes as the ledger's fact (or party travel), never from this game's copy of them. The
	// put-back alone would leave a swing open and a swing shut on screen, again and again while the body leans on the door.
	inline bool RefuseDoorUse(bool a_on, bool a_byBody) { return a_on && a_byBody; }
	// (r1045, with BodyUsesNoDoor) A refused press is no use: it is not remembered as who last used the door. The engine presses again and again
	// while the body stands at a shut door, so a lock our own player picks there would be taken for the body's doing: not told, then put back.
	inline bool UseCounts(bool a_refuses, const Causer& a_by, bool a_door) { return !(a_refuses && a_door && a_by.kind == CauserKind::kAvatar); }
	// (r1045, 12-25, [Experimental] DoorPutBackWhole) What to put back, after kDriftGrace, for a door or lock change this game did not tell
	// (Mirror::Observe refused it); none: nothing is wrong, or its own answer is on its way. nav-helgen-keep on build 467: 000F8239 opened by a
	// mate's body in all three games, "their game tells", nobody's did, 24 s to the end. PuppetDrift alone leaves two ways to stay wrong:
	//  - the ledger has no value (a door nobody ever moved: most doors of a first visit): a puppet's change goes back to what it was before the
	//    puppet touched it, which is the other of the two values. That is shown here only, never told (Mirror::Showing: its echo is not news);
	//  - a causer-less door change refused as an echo of a value told moments ago, while the ledger has since moved on: the ledger's goes back
	//    on. (Not a lock's: this game unlocks a door itself to open it as the ledger has it, and that unlock is refused as an echo on purpose.)
	// `a_live`: the ledger held here is this connection's, replayed. `a_pending`: a change of our own player's is in flight, its answer decides.
	inline std::optional<std::int32_t> NotToldPutBack(Cls a_c, const Causer& a_by, std::int32_t a_value, std::optional<std::int32_t> a_ledger, bool a_live,
		bool a_pending, bool a_bodies, bool a_whole)
	{
		if (a_c != Cls::kDoor && a_c != Cls::kLock) {
			return std::nullopt;
		}
		const bool puppet = PuppetDrift(a_c, a_by, a_bodies);
		if (a_ledger) {
			const bool echo = a_whole && a_c == Cls::kDoor && a_by.kind == CauserKind::kNone && a_live && !a_pending;
			return *a_ledger != a_value && (puppet || echo) ? a_ledger : std::nullopt;
		}
		return a_whole && puppet && a_live && !a_pending && (a_value == 0 || a_value == 1) ? std::optional<std::int32_t>(1 - a_value) : std::nullopt;
	}
	// The rule before the pipeline (for the matrix's baseline): our player, or an actor only in the world host's game; nothing causer-less.
	inline Attribution AttributeLegacy(Cls a_c, const Causer& a_causer, bool a_iAmHost, bool a_subjectHere = false)
	{
		if (a_causer.kind == CauserKind::kMyPlayer) {
			return { true, Cause::kPlayer, "legacy: our player" };
		}
		if (a_c == Cls::kDeath) {
			return { a_subjectHere, Cause::kNpc, "legacy: DeathRelay (the victim's simulator only)" };
		}
		if (a_causer.kind == CauserKind::kActor && a_causer.simulatedHere && a_iAmHost) {
			return { true, Cause::kNpc, "legacy: an NPC in the host's game" };
		}
		return { false, Cause::kScript, "legacy: not shared" };
	}

	// ---- messages ---------------------------------------------------------------------------------------------------------------
	namespace detail
	{
		inline std::vector<std::string_view> Split(std::string_view a_s)
		{
			std::vector<std::string_view> out;
			std::size_t                   i = 0;
			while (i < a_s.size()) {
				while (i < a_s.size() && a_s[i] == ' ') {
					++i;
				}
				const auto b = i;
				while (i < a_s.size() && a_s[i] != ' ') {
					++i;
				}
				if (i > b) {
					out.push_back(a_s.substr(b, i - b));
				}
			}
			return out;
		}
		template <class T>
		bool Num(std::string_view a_s, T& a_out, int a_base = 10)
		{
			const auto r = std::from_chars(a_s.data(), a_s.data() + a_s.size(), a_out, a_base);
			return r.ec == std::errc() && r.ptr == a_s.data() + a_s.size();
		}
		inline std::string Hex(std::uint32_t a_v)
		{
			char b[9];
			std::snprintf(b, sizeof b, "%08X", a_v);
			return b;
		}
		inline bool CauseOf(std::string_view a_s, Cause& a_out)
		{
			if (a_s.size() != 1 || std::string_view("pnsra").find(a_s[0]) == std::string_view::npos) {
				return false;
			}
			a_out = static_cast<Cause>(a_s[0]);
			return true;
		}
	}

	struct Change
	{
		Cls           cls{};
		std::uint32_t subject{};
		std::int32_t  value{};
		Cause         cause{ Cause::kScript };
		std::uint32_t causer{}, space{}, cell{}, oseq{};
		std::uint32_t scope{ kShared };
	};
	inline std::string Encode(const Change& a_c)
	{
		return std::string(Info(a_c.cls).name) + " " + detail::Hex(a_c.subject) + " " + std::to_string(a_c.value) + " " + static_cast<char>(a_c.cause) + " " +
		       detail::Hex(a_c.causer) + " " + detail::Hex(a_c.space) + " " + detail::Hex(a_c.cell) + " " + std::to_string(a_c.oseq) +
		       (a_c.scope ? " " + detail::Hex(a_c.scope) : std::string());
	}
	inline std::optional<Change> DecodeChange(std::string_view a_p)
	{
		const auto t = detail::Split(a_p);
		Change     c;
		const auto cls = (t.size() == 8 || t.size() == 9) ? ParseCls(t[0]) : std::nullopt;
		if (!cls || !detail::Num(t[1], c.subject, 16) || !detail::Num(t[2], c.value) || !detail::CauseOf(t[3], c.cause) || !detail::Num(t[4], c.causer, 16) ||
			!detail::Num(t[5], c.space, 16) || !detail::Num(t[6], c.cell, 16) || !detail::Num(t[7], c.oseq) || c.subject == 0 ||
			(t.size() == 9 && !detail::Num(t[8], c.scope, 16))) {
			return std::nullopt;
		}
		c.cls = *cls;
		return c;
	}

	struct Set
	{
		Cls           cls{};
		std::uint32_t subject{};
		std::int32_t  value{};
		Cause         cause{ Cause::kScript };
		std::uint32_t causer{};
		std::uint16_t by{};  // the player whose game reported it (0: the server or the story)
		std::uint32_t oseq{};
		std::uint64_t sseq{};
		std::uint32_t epoch{};
		std::uint32_t scope{ kShared };
	};
	inline std::string Encode(const Set& a_s)
	{
		return std::string(Info(a_s.cls).name) + " " + detail::Hex(a_s.subject) + " " + std::to_string(a_s.value) + " " + static_cast<char>(a_s.cause) + " " +
		       detail::Hex(a_s.causer) + " " + std::to_string(a_s.by) + " " + std::to_string(a_s.oseq) + " " + std::to_string(a_s.sseq) + " " + detail::Hex(a_s.epoch) +
		       (a_s.scope ? " " + detail::Hex(a_s.scope) : std::string());
	}
	inline std::optional<Set> DecodeSet(std::string_view a_p)
	{
		const auto t = detail::Split(a_p);
		Set        s;
		const auto cls = (t.size() == 9 || t.size() == 10) ? ParseCls(t[0]) : std::nullopt;
		if (!cls || !detail::Num(t[1], s.subject, 16) || !detail::Num(t[2], s.value) || !detail::CauseOf(t[3], s.cause) || !detail::Num(t[4], s.causer, 16) ||
			!detail::Num(t[5], s.by) || !detail::Num(t[6], s.oseq) || !detail::Num(t[7], s.sseq) || !detail::Num(t[8], s.epoch, 16) ||
			(t.size() == 10 && !detail::Num(t[9], s.scope, 16))) {
			return std::nullopt;
		}
		s.cls = *cls;
		return s;
	}

	struct Deny
	{
		Cls           cls{};
		std::uint32_t subject{};
		std::uint32_t oseq{};
		std::string   why;
	};
	inline std::optional<Deny> DecodeDeny(std::string_view a_p)
	{
		const auto t = detail::Split(a_p);
		Deny       d;
		const auto cls = t.size() >= 3 ? ParseCls(t[0]) : std::nullopt;
		if (!cls || !detail::Num(t[1], d.subject, 16) || !detail::Num(t[2], d.oseq)) {
			return std::nullopt;
		}
		d.cls = *cls;
		d.why = t.size() > 3 ? std::string(t[3]) : "";
		return d;
	}

	struct Unset
	{
		Cls           cls{};
		std::uint32_t subject{};
		std::uint64_t sseq{};
		std::uint32_t epoch{};
	};
	inline std::optional<Unset> DecodeUnset(std::string_view a_p)
	{
		const auto t = detail::Split(a_p);
		Unset      u;
		const auto cls = t.size() >= 4 ? ParseCls(t[0]) : std::nullopt;
		if (!cls || !detail::Num(t[1], u.subject, 16) || !detail::Num(t[2], u.sseq) || !detail::Num(t[3], u.epoch, 16)) {
			return std::nullopt;
		}
		u.cls = *cls;
		return u;
	}

	inline std::uint64_t Key(Cls a_c, std::uint32_t a_subject) { return (static_cast<std::uint64_t>(a_c) << 32) | a_subject; }
	inline Cls KeyCls(std::uint64_t a_k) { return static_cast<Cls>(a_k >> 32); }
	inline std::uint32_t KeySubject(std::uint64_t a_k) { return static_cast<std::uint32_t>(a_k); }

	// ---- (r747) a trigger volume the server runs: this game's own copy of it does not fire ---------------------------------------------
	// The server runs the story's trigger volumes from every player's pose (server-rs storytrig.rs) and from the NPCs it moves or a game
	// runs (r683): each crossing runs the volume's OnTriggerEnter / OnTriggerLeave on the server once, and what its script changes (a stage,
	// an enable fact) is told to every game. Each game's engine ran them too, for its own player and for every body it holds: batch-1214-0224
	// stall-mq204-81-activate, 000B39C6 (defaultSetStageTrigSCRIPT, disableWhenDone) disabled itself and set MQ204 82 in Freya's game at her
	// entry and in Bjorn's 4.1 s later while the server's party gate held its own copy 11.2 s for the whole party: the stage reports were
	// refused and put back, the box wrong on two screens 13.8 s and 9.2 s (r744 NOTES cause B). A game doing the server's work.
	// The server tells each game, at its join, which volumes are its alone (`hold` below: storytrig.rs `server_alone`); that game's engine
	// (ServerTriggers, r747, productionized by r760: no switch any more) never runs their enter or leave event for a body the server tests itself (client Quests.cpp: a
	// TESTriggerEnterEvent / TESTriggerLeaveEvent sink prepended before the VM's, returning kStop): its copy neither changes its own state
	// nor sets a stage; the server's firing is the one that counts, and every game is told its outcome.
	// Wire (ModEvent namespace kTrigNs, server -> one game, reliable, at every join and resume): hold "<p|pn> <part>/<parts> <form> .."
	//   p: the server tests every player's pose; pn: and the living placed NPCs (its own movers, and the NPCs a game runs at their owner's
	//   report, r683). A list too long for one message comes in parts 1..n; part 1 starts a new list (a new server or a rejoin).
	// Delivery kind: fact (static for a server run: its catalogue's volumes; sent again whole on every join).
	inline constexpr std::string_view kTrigNs = "shieldkin.trig";
	inline constexpr std::string_view kTrigHold = "hold";
	// (r955, server racks.rs SK_RACK_TRIGGERS) whole "<pn> <part>/<parts> <form> ..", the same wire and delivery kind as `hold`: of those volumes,
	// the ones whose EVERY body is the server's, an item, a corpse or a created actor too: the weapon racks' boxes, where the server knows
	// the weapon on the rack. Build 458: each game's rack script disabled its own copy of a rack for its own weapon or player.
	inline constexpr std::string_view kTrigWhole = "whole";
	// Who crossed a volume in this game's engine (the engine's action reference).
	enum class TrigBody : std::uint8_t
	{
		kOurPlayer,     // this game's player
		kPlayerBody,    // another player's body here: the server has that player's own pose
		kNpc,           // a living placed actor (a form id below 0xFF000000)
		kCreatedActor,  // a living actor made at run time (an 0xFF id): the server knows no base or place for it
		kDeadActor,     // a corpse: no body the server tests
		kThing          // an item, a projectile: the server ports no item in a volume (storytrig.rs "Not ported")
	};
	// Is this game's own engine event for a volume dropped (its scripts and its aliases' never hear it)? Only on a server that runs the quests,
	// for a volume the server named in its `hold` list, and for a body the server itself tests: a player always, a placed NPC when the server
	// said `pn`. Anything else stays the engine's as before (a created actor, a corpse, an item: the server tests none). (r760: the
	// [Experimental] ServerTriggers gate argument is gone with its off path)
	constexpr bool DropOwnTrigger(bool a_serverRuns, bool a_listed, bool a_npcs, TrigBody a_body, bool a_whole = false)
	{
		if (!a_serverRuns || !a_listed) {
			return false;
		}
		if (a_whole) {
			return true;
		}
		switch (a_body) {
		case TrigBody::kOurPlayer:
		case TrigBody::kPlayerBody:
			return true;
		case TrigBody::kNpc:
			return a_npcs;
		default:
			return false;
		}
	}
	struct TrigHold
	{
		bool                       npcs{ false };
		int                        part{ 0 }, parts{ 0 };
		std::vector<std::uint32_t> forms;
	};
	inline std::optional<TrigHold> ParseTrigHold(std::string_view a_payload)
	{
		const auto t = detail::Split(a_payload);
		if (t.size() < 2 || (t[0] != "p" && t[0] != "pn")) {
			return std::nullopt;
		}
		TrigHold   h;
		const auto slash = t[1].find('/');
		if (slash == std::string_view::npos || !detail::Num(t[1].substr(0, slash), h.part) || !detail::Num(t[1].substr(slash + 1), h.parts) || h.part < 1 ||
			h.parts < h.part || h.parts > 4096) {
			return std::nullopt;
		}
		h.npcs = t[0] == "pn";
		for (std::size_t i = 2; i < t.size(); ++i) {
			std::uint32_t f = 0;
			if (!detail::Num(t[i], f, 16) || f == 0) {
				return std::nullopt;  // (malformed: the part is dropped whole)
			}
			h.forms.push_back(f);
		}
		return h;
	}
	// The list a game keeps (server numbering): the parts of the latest list. Part 1 starts it afresh; each part's forms count as they come
	// (a volume is the server's alone from the part that names it); complete once every part came.
	class TrigHoldSet
	{
	public:
		// false: refused (a part of no list, a part count that differs from its list's)
		bool Take(const TrigHold& a_h)
		{
			if (a_h.part == 1) {
				forms_.clear();
				seen_.clear();
				parts_ = a_h.parts;
				npcs_ = a_h.npcs;
			} else if (parts_ == 0 || a_h.parts != parts_ || a_h.npcs != npcs_) {
				return false;
			}
			seen_.insert(a_h.part);
			forms_.insert(a_h.forms.begin(), a_h.forms.end());
			return true;
		}
		[[nodiscard]] bool        Has(std::uint32_t a_form) const { return forms_.contains(a_form); }
		[[nodiscard]] bool        Npcs() const { return npcs_; }
		[[nodiscard]] bool        Complete() const { return parts_ > 0 && static_cast<int>(seen_.size()) == parts_; }
		[[nodiscard]] std::size_t Size() const { return forms_.size(); }
		void                      Clear()
		{
			forms_.clear();
			seen_.clear();
			parts_ = 0;
			npcs_ = false;
		}

	private:
		std::unordered_set<std::uint32_t> forms_;
		std::unordered_set<int>           seen_;
		int                               parts_{ 0 };
		bool                              npcs_{ false };
	};

	// ---- two-state activators (act2): the value a game reads, and the SetOpen it asks for (client/src/Quests.cpp) ---------------------------
	// default2StateActivator.SetOpen (and dunCGdefault2StateActivator's, the same code) goes to state "busy", plays the animation AND WAITS for it,
	// and only then sets isOpen: Helgen Keep's portcullis 000F823B is "busy" ~4.5 s with isOpen still the old value. Read as isOpen, the game that
	// raised it told the party 4.5 s late and every other game started its own animation then: each screen 4.5 s behind the raiser's, and the
	// server's divergence detector (3 s open grace, 1.5 s reports) logged it or not by the reports' phase (gym ladder on main d9e6773b:
	// sc-act2-script-normal and -only-in-guest-normal FAIL on no_divergence 000F823B, "Bjorn(#3)=closed (since 36.8)"; PASS in other runs with the
	// same 4.5-5 s lag). What a game shows is where the gate is going, as a door's "opening" is open: busy, it is the opposite of the isOpen it
	// started from, remembered for the whole move. The instant between isOpen's assignment and the script leaving "busy" reads busy with the new
	// isOpen: that is not the way back. Busy with the new isOpen for kTwoStateTurn is: a SetOpen the other way, waiting on "busy", began at once.
	inline constexpr double kTwoStateTurn = 0.5;
	class TwoStateHeading
	{
	public:
		bool Shown(bool a_isOpen, bool a_busy, double a_now)
		{
			if (!a_busy) {
				_heading.reset();
				return a_isOpen;
			}
			if (_heading && a_isOpen != _from) {  // (this move's isOpen is set: its last instant, or the next move began)
				if (!_flipAt) {
					_flipAt = a_now;
				} else if (a_now - *_flipAt >= kTwoStateTurn) {
					_heading.reset();
				}
			}
			if (!_heading) {
				_heading = !a_isOpen, _from = a_isOpen, _flipAt.reset();
			}
			return *_heading;
		}

	private:
		std::optional<bool>   _heading;
		bool                  _from{ false };
		std::optional<double> _flipAt;
	};
	// A told value already waiting for its SetOpen keeps its last try: the same Set told again (a replay, the seed and the fixture at a fresh
	// start) re-armed the try at once while the first SetOpen still played, and each extra SetOpen(true), queued behind "busy", ran after the party's
	// later 0: the gate rose again in that game alone (sc-act2-script-only-in-guest-normal, Freya: three "000F823B loaded here, not yet open:
	// SetOpen(true)" within 40 ms at 20:01:46, shut as told at 20:01:55, then open again and told at 20:02:00.5: DIVERGED server=closed Freya=open).
	inline bool TwoStateRearm(std::optional<bool> a_waiting, bool a_told) { return !a_waiting || *a_waiting != a_told; }
	// (mq-run round 286) A two-state activator in transition: batch-1202-1033 2bfe5bbf, Karthspire's drawbridge 0004EFBA (11.333 s to lower).
	// Bjorn's game opened it, applied its own "open" echo with SetOpen(true) while the bridge still moved (isOpen reads the old value until
	// the animation ends), that call waited on "busy" past the command queue's 5 s, its door sink then read the raw isOpen mid-move and told
	// "shut", and the three games relayed open/shut ten times in 0.3 s. The rules, one place for the client and the netbot:
	//  - apply (TwoStateApply): a told value already shown, or the one it is moving toward (the heading), is acked and done, never re-applied;
	//    while it moves the other way nothing is called (its script's SetOpen would queue behind "busy"); a SetOpen of ours toward the same
	//    value within kTwoStateSettle is still on its way (the script not yet "busy"): wait, never a second one.
	//  - report (TwoStateReport): a reading is where it is heading, never the raw isOpen mid-move; while it moves only our own use of it
	//    is told (its heading, at once); a causer-less reading taken while it moves, or while a told value is being put on here, is not news.
	inline constexpr double kTwoStateSettle = 12.0;  // the longest settle in tools/linux/activator_settle.json (11.333 s) and a margin
	enum class TwoStateStep
	{
		kDone,     // shown (or heading there): acked
		kWait,     // moving the other way, or our SetOpen toward it is on its way
		kSetOpen,  // call its script's SetOpen once
	};
	inline TwoStateStep TwoStateApply(bool a_want, bool a_shown, bool a_busy, std::optional<double> a_sinceOwnApplyToward)
	{
		if (a_shown == a_want) {
			return TwoStateStep::kDone;
		}
		if (a_busy || (a_sinceOwnApplyToward && *a_sinceOwnApplyToward < kTwoStateSettle)) {
			return TwoStateStep::kWait;
		}
		return TwoStateStep::kSetOpen;
	}
	inline bool TwoStateReport(bool a_busy, bool a_ownUse, bool a_toldPending) { return !a_toldPending && (!a_busy || a_ownUse); }

	// ---- the scan record (mq-run rounds 286, 289): two-state activators and puzzles have no engine event, so the client scans those near its
	// player each second (client/src/StatePipe.cpp) and the netbot does the same (tools/netbot/state_sim.h --sp-scan); one record, one rule.
	//  - a reading taken while it moves (not settled) is no change; an act2 subject already in the record stays "in sight" meanwhile;
	//  - not in the record, or missing from the scans longer than kScanGap: a baseline (its 3D just loaded here: the ledger is put over the
	//    save's, never told);
	//  - Forget() on a save load, a new game, any loading screen and arrival in another space ([Experimental] ScanRebaseline): the record is
	//    the view before the load, and each subject's first scan after is a baseline (round 271's stale save told as a change, the old rule).
	inline constexpr double kScanGap = 2.5;  // s: missing from the scans longer than this, it is seen anew (at load)
	class ScanRecord
	{
	public:
		enum class Step
		{
			kMoving,    // not settled: no reading
			kBaseline,  // first seen (again): the ledger's value is put on, nothing told
			kSame,      // as last scanned
			kChange     // a change: observed (Mirror::Observe)
		};
		Step See(std::uint32_t a_form, Cls a_c, std::int32_t a_value, bool a_settled, double a_now)
		{
			if (!a_settled) {
				if (a_c == Cls::kAct2 && _seen.contains(a_form)) {
					_at[a_form] = a_now;  // (still in sight while it moves; once it rests it is compared with the record, not a load)
				}
				return Step::kMoving;
			}
			const auto it = _seen.find(a_form);
			const auto last = _at.find(a_form);
			const bool atLoad = it == _seen.end() || last == _at.end() || a_now - last->second > kScanGap;
			_at[a_form] = a_now;
			if (atLoad) {
				_seen[a_form] = { a_c, a_value };
				return Step::kBaseline;
			}
			if (it->second == std::pair{ a_c, a_value }) {
				return Step::kSame;
			}
			it->second = { a_c, a_value };
			return Step::kChange;
		}
		void        Forget() { _seen.clear(), _at.clear(); }
		void        Drop(std::uint32_t a_form) { _seen.erase(a_form); }
		std::size_t Size() const { return _seen.size(); }
		void        Bound(std::size_t a_max)
		{
			if (_seen.size() > a_max) {
				Forget();  // (bounded; relearned by the next scans)
			}
		}

	private:
		std::map<std::uint32_t, std::pair<Cls, std::int32_t>> _seen;  // server form -> the state last scanned
		std::map<std::uint32_t, double>                       _at;    // server form -> when the scan last saw it
	};

	// ---- the mirror: one game's view of the ledger, and its own changes in flight ----------------------------------------------------
	inline constexpr double kTimeout = 3.0;    // an own change the server never answered is undone to the ledger after this
	// A causer-less change to a value the server told this game within kApplyEcho before is this game's engine carrying out that told value (a
	// two-state activator's SetOpen runs its animation, then its script's state flips), not a new change, even when the server has moved on since:
	// sc-act2-script-normal (batch-1118-0857): the gate's seeded open (1) reached each game at its fresh start, a 0 came in meanwhile, and each
	// game's engine finishing the told 1 was told back as a witness ("SPLIT act2 000F823B: #1=0 #3=1"), the games disagreeing every run.
	inline constexpr double kApplyEcho = 4.0;
	inline constexpr double kLoadSettle = 3.0;  // after a subject loads, a causer-less change of it is its cell's own setup (the save), not news
	// A server-simulated NPC's seat or hand shown otherwise here is put back after this (the server's sim may be about to say the same). Every other
	// screen is wrong meanwhile: the door in Freya's game was wrong 4.5 s with 3 s here (seen 1 s late, the grace, 1 s to swing back), sc-door-script-only-in-guest-normal.
	inline constexpr double kDriftGrace = 0.75;

	// ---- showing the ledger's value here (the client's ApplyWants, client/src/StatePipe.cpp; the netbot's state_sim.h runs the same rule) ----
	// A door, lock or enable the ledger has is put on the reference at once: the first frame it is here (a door's 3D, an enable's or a lock's cell
	// attached). Then it is held for kHold after the load: its cell's own setup (an OnLoad or OnCellAttach script, the engine's load-time events)
	// may still set it the save's way, and every time the reference shows otherwise in that window the ledger's is put back at once (a causer-less
	// change then is not news either: Mirror::Observe's kLoadSettle, the same window). Waiting kSettle (1.5 s) after the load for that setup instead
	// showed the save's door or enable 1.5 s on every screen that loaded it (late joiners, away players, resets, a restarted server: the gym's
	// sc-door-script-late and lock-on-load desyncs of 11-07); counted from the fact's arrival it held every live door 1.5 s (batch-1107-0451).
	// One loaded before this game saw it load counts as long loaded. A command that did not take is tried again after a doubling gap; one that
	// took and was undone by the setup is put back at once (the tries start over).
	inline constexpr double kHold = kLoadSettle;
	inline constexpr double kSettle = 1.5;  // (the rule before 11-08: a door or enable waited this long after its load; the matrix's `settle` baseline)
	inline double           SettleFrom(std::optional<double> a_loadSeen, double a_now) { return a_loadSeen ? *a_loadSeen : a_now - kHold; }
	inline double           RetryGap(int a_tries) { return 2.5 * static_cast<double>(1 << (a_tries < 3 ? a_tries : 3)); }
	inline bool             WantDue(double a_now, double a_tried, int a_tries) { return a_tries == 0 || a_now - a_tried >= RetryGap(a_tries); }
	// (r1095, 12-28, [Experimental] EnablePutSeen) The tries after a put-on that the engine shows the moment it is made (an enable: a flag). It took: what
	// differs at the next look is an undo (put back after kPutBackGrace), not a command that has not taken (tried again after RetryGap(1), 5 s: rack
	// 00035A4B in Helgen Keep, build 473, disabled here and enabled again by an older queued call within the frame, wrong 3.7 s and more).
	inline int              TriesAfterPut(bool a_on, bool a_showsIt, int a_tries) { return a_on && a_showsIt ? 0 : a_tries; }
	// (r1045, 12-25, [Experimental] DoorStalledSwing) A door that swings is not touched until its swing ends (a second), but a swing can stand
	// still: gate 000A8987 on Whiterun's road, 5900 units from every player (build 467, walk-short): opened as the ledger had it, "opening" in all
	// three engines from then on (no open event, no "applied" line, 50 s), so the server's 0 a second later waited for its end for ever, silently.
	// A swing the wrong way longer than kSwingMost is stalled: the ledger's value is put on over it. One the right way is shown so already.
	inline constexpr double kSwingMost = 1.5;  // (the hinged doors' Open and Close sequences are one second long, docs/re/AI.md 7.3 "Swing")
	inline bool SwingStalled(bool a_on, bool a_settled, bool a_headingRight, double a_movingFor) { return a_on && !a_settled && !a_headingRight && a_movingFor >= kSwingMost; }
	// (r1126, 12-29, [Experimental] DoorSwingSince) Since when the swing a want finds a door in has gone on: the want's first look, unless this game was
	// told that same way by the story `a_toldFor` seconds ago (Doors.h ToldOpenFor) and it has not come to rest since. Section 00-mq101-368-380, build
	// 475e, door 000938F9: told shut at the load, its swing stood still on two screens for 11 s; the first fact of it (open) began the 1.5 s there
	// and then, and the server shut it again 1 s later: never shown.
	inline double SwingFrom(bool a_on, bool a_opening, std::optional<bool> a_toldOpen, double a_toldFor, double a_now)
	{
		return a_on && a_toldOpen && *a_toldOpen == a_opening && a_toldFor > 0.0 ? a_now - a_toldFor : a_now;
	}
	// (r1126, 12-29, [Experimental] DoorLedgerWins) The story's older word on a door (Doors.cpp g_wanted, no ledger in it) against the server's fact.
	// Gate 000AA79F, probe-r891-idle-marker, 29 Dec 06:54: "open" waited 34.8 s on a swing that stood still; the server shut the gate, the old word opened
	// it again, and that SetOpen, caught as the story's, filed the word anew with its tries at 0: shut and opened every 1.5 s, 124 times on one screen.
	// a_want, a_ledger: 0 / 1; a_ledger < 0: the server holds no value of it (the story's word is all there is); any other a_want says nothing of it.
	inline bool StoryWantStands(bool a_on, int a_want, int a_ledger) { return !a_on || (a_want != 0 && a_want != 1) || a_ledger < 0 || a_ledger == a_want; }
	// The same word again while the first still waits is that word (our own SetOpen for it, run): its tries and its time stay. One given up starts over.
	inline bool StoryWantIsNew(bool a_on, bool a_sameWaits, bool a_givenUp) { return !a_on || !a_sameWaits || a_givenUp; }
	// Shown as the ledger has it: still held (kept, the tries start over) while its cell's setup may undo it, or done. Only what this game had
	// to put on is held (its load showed otherwise); one whose load already showed the ledger's has nothing for the setup to undo.
	inline bool             WantHeld(double a_now, double a_loadedAt) { return a_now - a_loadedAt < kHold; }
	// Undone in the hold, it is put back after this, not at once: a change of this game's own (a script that ran here, told by the others too)
	// is the party's newer fact on its way, and putting the old one back over it showed the door swinging back and forth (gym batch-1108-0649).
	// The setup's undo is shown this long more (inside kShowBudget).
	inline constexpr double kPutBackGrace = 0.25;
	// The headless budget for that (tools/test/statechange_matrix.py): the gym fails a scene whose subject was wrong on any screen > 1.5 s
	// (desync.rs), and the engine's own apply and the digest's cadence take their part of that, so a game must show a fact it has been told,
	// or a reference it has just loaded, within this long.
	inline constexpr double kShowBudget = 1.0;

	// Load-time state is not a change (gym batch-1107-1858: 3 lock SPLITs, one game's load said unlocked, another's locked). The engine fires
	// TESLockChangedEvent (and can fire TESOpenCloseEvent) while it builds a reference: a save's load, or a cell buffered into memory, sets the
	// plugin's lock and then the save's change form over it (a 0 then a 1 for one door), for references in cells that are not even attached
	// (dozens per load, cell-less persistent ones too). No causer did that. A causer-less door or lock event for a reference with no 3D here, or
	// while this game loads (the loading menu, and kLoadSettle after it), is the save's baseline and is never told: the ledger owns that state,
	// and the game is put to the ledger's value once the reference is shown. A player's or an NPC's doing (it has a causer) is told regardless.
	inline bool LoadTime(Cls a_c, const Causer& a_by, bool a_subject3D, bool a_gameLoading)
	{
		return (a_c == Cls::kDoor || a_c == Cls::kLock) && a_by.kind == CauserKind::kNone && (!a_subject3D || a_gameLoading);
	}

	struct MirrorStats
	{
		std::uint64_t reported{}, notReporter{}, notNews{}, settling{}, notReady{}, applied{}, stale{}, deferred{}, kept{}, denied{}, timedOut{}, unset{}, epochs{}, otherScope{}, atLoad{};
	};

	// ---- acks and digests (server-rs/src/desync.rs) -------------------------------------------------------------------------------
	// Every game acks the highest fact sequence number it has applied, and digests what its engine SHOWS of the server-tracked state of
	// each cell it has attached: game -> server `dig "<epoch> <ack> <class mask> <cell>:<n>:<hash> ..."` (a stream: ~1.5 s, and at once when
	// it changes, at most 4 a second; at most kDigCells cells). Only on a mismatch the server asks `dq "<cell> <class>:<SUBJECT> ..."`, and the
	// game answers `dv "<cell> <class>:<SUBJECT>=<shown>/<mirror> ..."` (`-`: not loaded here; `x`, r1023: a character a quest created that has no body
	// here at all, the client's CastDigestRules.h; `?`: no fact in its mirror). Delivery kind:
	// stream (dig: latest wins), event (dq/dv: answered once, a lost one is asked again by the next mismatch).
	inline constexpr std::size_t   kDigCells = 16;
	inline constexpr double        kDigEvery = 1.5;
	inline constexpr double        kDigMin = 0.25;
	inline constexpr std::uint64_t kFnvOffset = 0xcbf29ce484222325ull;
	inline std::uint64_t           Fnv1a(std::uint64_t a_h, std::string_view a_s)
	{
		for (unsigned char c : a_s) {
			a_h ^= c;
			a_h *= 0x100000001b3ull;
		}
		return a_h;
	}
	inline constexpr std::uint32_t ClassBit(Cls a_c) { return 1u << static_cast<std::uint32_t>(a_c); }
	// The classes digested in this build: the ones with a fixed cell and an engine value every game can read.
	inline constexpr std::uint32_t kDigestMask = ClassBit(Cls::kDoor) | ClassBit(Cls::kLock) | ClassBit(Cls::kDeath) | ClassBit(Cls::kEnable);
	struct Shown
	{
		Cls           cls;
		std::uint32_t subject;
		std::int32_t  value;
	};
	// (facts, FNV-1a 64 over `<class> <SUBJECT> <value>\n` in (class name, subject) order): the same bytes as statepipe.rs cell_digest
	inline std::pair<std::uint32_t, std::uint64_t> Digest(std::vector<Shown> a_v)
	{
		std::sort(a_v.begin(), a_v.end(), [](const Shown& a, const Shown& b) {
			const auto na = Info(a.cls).name, nb = Info(b.cls).name;
			return na != nb ? na < nb : a.subject < b.subject;
		});
		std::uint64_t h = kFnvOffset;
		char          line[64];
		for (const auto& s : a_v) {
			const int n = std::snprintf(line, sizeof line, "%.*s %08X %d\n", static_cast<int>(Info(s.cls).name.size()), Info(s.cls).name.data(), s.subject, s.value);
			h = Fnv1a(h, std::string_view(line, static_cast<std::size_t>(n)));
		}
		return { static_cast<std::uint32_t>(a_v.size()), h };
	}

	// (r1050, [Experimental] DigestStamps) Since when this game has shown each value, by its own looks at the engine (every digest and every
	// answer): an answer then says when a wrong value came and went, and the server need not time it by when it asked. After the answer's
	// entries, on the server's clock: ` ~<class>:<SUBJECT>@<first>,<other>,<value>,<run>`: the first look at which it showed this value, the last
	// look at which it showed another (`-`: none known), that value (`-`: not loaded here, `x`: nobody), and the first look of that one's run
	// (server-rs/src/desync.rs `Stamp`; an older server skips the word, it has no `=`).
	class ShownTimes
	{
	public:
		static constexpr std::int32_t kNobody = INT32_MIN;  // (`x`; desync.rs NOBODY)
		static constexpr double       kNews = 30.0;         // a value shown for longer than this, and the ledger's, needs no stamp
		static constexpr std::size_t  kMax = 48;            // (desync.rs KEYS_PER_ASK)
		using Value = std::optional<std::int32_t>;          // (nothing: not loaded here)

		void Look(Cls a_c, std::uint32_t a_subject, Value a_v, double a_now)
		{
			if (_subs.size() > 65536) {
				_subs.clear();  // (bounded)
			}
			const auto [it, first] = _subs.try_emplace(Key(a_c, a_subject), Sub{ { a_v, a_now, a_now }, std::nullopt });
			if (first) {
				return;
			}
			auto& s = it->second;
			if (s.now.value == a_v) {
				s.now.last = a_now;
			} else {
				s.was = s.now;
				s.now = { a_v, a_now, a_now };
				_changed = a_now;
			}
		}
		// A loading screen came between: what was shown before it says nothing of what is shown after.
		void Forget() { _subs.clear(); }
		// When a look last found another value than the look before it.
		[[nodiscard]] double Changed() const { return _changed; }

		// Whether an answer about it carries a stamp: it is not the ledger's value, or it is new.
		[[nodiscard]] bool Says(std::uint64_t a_key, Value a_ledger, double a_now) const
		{
			const auto it = _subs.find(a_key);
			return it != _subs.end() && it->second.now.value && (it->second.now.value != a_ledger || a_now - it->second.now.first < kNews);
		}
		// Its stamp: `a_server` is the server's time at our `a_now`, whose seconds run `a_scale` to one of ours.
		[[nodiscard]] std::string Stamp(std::uint64_t a_key, double a_now, double a_server, double a_scale = 1.0) const
		{
			const auto it = _subs.find(a_key);
			if (it == _subs.end()) {
				return {};
			}
			const auto& s = it->second;
			auto        at = [&](double a_t) {
				char b[32];
				std::snprintf(b, sizeof b, "%.3f", a_server - (a_now - a_t) * a_scale);
				return std::string(b);
			};
			char head[64];
			const auto name = Info(KeyCls(a_key)).name;
			std::snprintf(head, sizeof head, " ~%.*s:%08X@", static_cast<int>(name.size()), name.data(), KeySubject(a_key));
			auto word = [](Value a_v) { return !a_v ? std::string("-") : *a_v == kNobody ? std::string("x") : std::to_string(*a_v); };
			return head + at(s.now.first) + (s.was ? "," + at(s.was->last) + "," + word(s.was->value) + "," + at(s.was->first) : std::string(",-,-,-"));
		}

	private:
		struct Run
		{
			Value  value;
			double first, last;
		};
		struct Sub
		{
			Run                now;
			std::optional<Run> was;
		};
		std::map<std::uint64_t, Sub> _subs;
		double                       _changed = -1e9;
	};

	class Mirror
	{
	public:
		explicit Mirror(std::uint32_t a_firstOseq = 1) :
			_oseq(a_firstOseq) {}

		// A change seen here. Returns the change to send, or nothing (`why` says why not).
		// `subjectHere`: (actor classes) the actor it happened to is simulated in this game. A causer-less change is told by every game
		// that sees it (a trigger or script that ran only here is the world's: the server has its witness; one that ran everywhere is
		// confirmed by the others; a game that saw otherwise is a split the server logs).
		std::optional<Change> Observe(Cls a_c, std::uint32_t a_subject, std::int32_t a_value, const Causer& a_causer, std::uint32_t a_space, std::uint32_t a_cell,
			double a_now, const char** a_why = nullptr, bool a_subjectHere = false, bool a_legacy = false, bool a_iAmHost = false)
		{
			auto say = [&](const char* w) { if (a_why) *a_why = w; };
			const Attribution at = a_legacy ? AttributeLegacy(a_c, a_causer, a_iAmHost, a_subjectHere) : Attribute(a_c, a_causer, a_subjectHere);
			if (!at.report) {
				++_stats.notReporter;
				say(at.why);
				return std::nullopt;
			}
			Sub& s = _subs[Key(a_c, a_subject)];
			if (s.known && s.expect == a_value) {
				++_stats.notNews;
				say("the party has it so already (an echo of an applied state, or a duplicate)");
				return std::nullopt;
			}
			if (at.cause == Cause::kScript && (!_ready || a_now < _readyAt)) {  // (seen before `ready`, handled after it: still the save's)
				++_stats.notReady;
				say("no causer, and the ledger has not been replayed to us yet: the save's state is not news");
				return std::nullopt;
			}
			if (at.cause == Cause::kScript && ((s.toldAt > 0.0 && s.told == a_value && a_now - s.toldAt < kApplyEcho) ||
												(s.prevToldAt > 0.0 && s.prevTold == a_value && a_now - s.prevToldAt < kApplyEcho))) {
				++_stats.notNews;
				say("no causer, the value the server told us moments ago: our engine carrying it out, not news");
				return std::nullopt;
			}
			if (at.cause == Cause::kScript && s.loadedAt > 0.0 && a_now - s.loadedAt < kLoadSettle) {
				++_stats.settling;
				say("no causer, just after it loaded: its cell's own setup (ledger > save)");
				return std::nullopt;
			}
			const bool bySubject = Info(a_c).who == Who::kSubject && a_subjectHere && !a_legacy && a_c != Cls::kHostile;  // (hostile: the causer is the thief)
			Change     c{ a_c, a_subject, a_value, at.cause, bySubject ? a_subject : a_causer.form, a_space, a_cell, _oseq++ };
			s.expect = a_value;
			s.known = true;
			if (Info(a_c).optimistic) {
				s.pending = c.oseq;
				s.pendingUntil = a_now + kTimeout;
			} else if (ActorClass(a_c)) {
				s.claimed = c.oseq;  // (r1002: its refusal is this claim's)
			}
			++_stats.reported;
			say(at.why);
			return c;
		}

		// This game is about to show the server's value (the client's apply of a set, a deny's undo or the ledger at a load): its engine's
		// own report of that value within kApplyEcho is not news (Observe).
		void Showing(Cls a_c, std::uint32_t a_subject, std::int32_t a_value, double a_now)
		{
			Sub& s = _subs[Key(a_c, a_subject)];
			if (s.toldAt > 0.0 && s.told != a_value) {
				s.prevTold = s.told, s.prevToldAt = s.toldAt;  // (the one before: its SetOpen may still be finishing when the new value is set out)
			}
			s.told = a_value;
			s.toldAt = a_now;
		}

		// (r744, [Experimental] SetupPutBack) A causer-less change Observe just refused as the load's own setup (settling: within kLoadSettle of
		// the subject's load here) or as the save's (seen before `ready`, handled after it) is not news, and it is not what this game may show
		// either: ledger > save, the hold's promise. Returns the ledger's value to put back: a door, lock or enable (the classes ApplyWants
		// shows), a ledger this connection has heard replayed (Live) that says otherwise, and no change of ours in flight (its answer decides).
		// Before, the client logged "not told: its cell's own setup (ledger > save)" and left the setup's value on screen: the weapon racks of
		// batch-1214-0204 stall-mq105-10-travel (their trigger's OnTriggerEnter disabled each rack 1.5 s after Bjorn's load) showed 0 against
		// the ledger's 1 for 74 s, acked and in the mirror, until the cell unloaded (the same in -0122, -0300 and 1213-2136). `a_now` is the
		// change's time, as given to Observe.
		[[nodiscard]] std::optional<std::int32_t> SetupUndo(Cls a_c, std::uint32_t a_subject, std::int32_t a_value, const Causer& a_causer, double a_now) const
		{
			if ((a_c != Cls::kDoor && a_c != Cls::kLock && a_c != Cls::kEnable) || a_causer.kind != CauserKind::kNone || !_live) {
				return std::nullopt;  // (a causer's doing is told, or its owner's to tell; no live ledger: the replay shows the ledger's when it comes)
			}
			const auto it = _subs.find(Key(a_c, a_subject));
			if (it == _subs.end() || !it->second.haveLedger || it->second.ledger == a_value || it->second.pending) {
				return std::nullopt;
			}
			const Sub& s = it->second;
			const bool settling = s.loadedAt > 0.0 && a_now - s.loadedAt < kLoadSettle;
			const bool beforeReady = a_now < _readyAt;
			return settling || beforeReady ? std::optional<std::int32_t>(s.ledger) : std::nullopt;
		}

		// A causer-less change seen at load (LoadTime): never told. Counted, the subject's settling starts, and the ledger's value to show is returned.
		std::optional<std::int32_t> AtLoad(Cls a_c, std::uint32_t a_subject, double a_now)
		{
			++_stats.atLoad;
			return Loaded(a_c, a_subject, a_now);
		}

		// The subject's 3D loaded here (its state is the save's, or its cell's setup). Returns the ledger's value to show, if any.
		std::optional<std::int32_t> Loaded(Cls a_c, std::uint32_t a_subject, double a_now)
		{
			Sub& s = _subs[Key(a_c, a_subject)];
			s.loadedAt = a_now;
			// Only a ledger this connection has heard replayed (`ready`): between a lost connection and the next `ready` the ledger held here
			// may be an old run's (a restarted server forgets it, Epoch, but only once its first word arrives). The join replay that follows
			// shows the live ledger's value (OnSet). batch-1119-2124 combat-continuity-ends: a wolf killed (by the server) before a gym fresh
			// start was loaded dead again by the old run's `death` while the games reloaded, told to the new run as a fresh death, and so on
			// through every later scene: dead at the start, the scene's resurrect undone in two games by that ledger.
			if (s.haveLedger && !s.pending && _live) {
				return s.ledger;
			}
			return std::nullopt;
		}

		// The server's set: the value this game must show now, or nothing (stale, or deferred behind our own change in flight).
		std::optional<std::int32_t> OnSet(const Set& a_s, std::uint16_t a_myId)
		{
			Epoch(a_s.epoch);
			if (a_s.scope != _scope && !_scopes.contains(a_s.scope)) {
				++_stats.otherScope;  // another copy's fact (a home instance we are not in): not ours to show
				return std::nullopt;
			}
			_acked = (std::max)(_acked, a_s.sseq);  // (the ack: sets arrive in the server's order, so the highest is cumulative)
			Sub& s = _subs[Key(a_s.cls, a_s.subject)];
			if (s.sseq != 0 && a_s.sseq < s.sseq) {
				++_stats.stale;
				return std::nullopt;
			}
			s.haveLedger = true;
			s.ledger = a_s.value;
			s.serverEnable = a_s.cls == Cls::kEnable && a_s.cause == Cause::kAuthority && a_s.by == 0;
			s.sseq = a_s.sseq;
			if (s.pending) {
				if (a_s.by == a_myId && a_s.oseq == s.pending) {
					s.pending = 0;  // ours, kept (the ledger now has it; if another came after, its set is newer and comes next)
					++_stats.kept;
				} else if (a_s.by == a_myId && a_s.oseq < s.pending) {
					++_stats.deferred;  // an older one of ours: the newer one is still on its way
					return std::nullopt;
				} else {
					++_stats.deferred;  // another's, while ours is in flight: shown once ours is settled (kept, denied or timed out)
					return std::nullopt;
				}
			}
			s.expect = s.ledger;
			s.known = true;
			++_stats.applied;
			return s.ledger;
		}

		// The server refused our change (or found it a duplicate). Returns the ledger's value to show (the undo), if it has one.
		std::optional<std::int32_t> OnDeny(const Deny& a_d)
		{
			Sub& s = _subs[Key(a_d.cls, a_d.subject)];
			if (!s.pending || a_d.oseq != s.pending) {
				// (r1002) a class not shown at once has nothing pending, but its engine made the change all the same. The first refusal brings the
				// server's `set` beside it; the same claim after that answer gets the verdict alone (statepipe.rs `answered_once`, r918), and this
				// game kept the claim: r998's `denied target`, then `state-final target 0010DE2A engine=2130706433 ledger=0`.
				if (denyPutsBack && ActorClass(a_d.cls) && s.claimed != 0 && a_d.oseq == s.claimed && s.haveLedger) {
					s.claimed = 0;
					s.expect = s.ledger;
					s.known = true;
					++_stats.denied;
					return s.ledger;
				}
				return std::nullopt;
			}
			s.pending = 0;
			++_stats.denied;
			if (!s.haveLedger) {
				s.known = false;
				return std::nullopt;
			}
			s.expect = s.ledger;
			return s.ledger;
		}

		bool denyPutsBack{ true };  // (r1002, [Experimental] DenyPutsBack)

		void OnUnset(const Unset& a_u)
		{
			Epoch(a_u.epoch);
			_acked = (std::max)(_acked, a_u.sseq);
			const auto it = _subs.find(Key(a_u.cls, a_u.subject));
			if (it != _subs.end() && (!it->second.haveLedger || a_u.sseq >= it->second.sseq)) {
				it->second.haveLedger = false;
				it->second.known = false;
				it->second.sseq = a_u.sseq;
				++_stats.unset;
			}
		}

		// The server says its ledger has been replayed to us: causer-less changes are believed from now on.
		// `a_now`: when it came; a change the sinks saw before it is the save's even if it is handled after (one frame's queue).
		void OnReady(std::uint32_t a_epoch, double a_now = 0.0)
		{
			Epoch(a_epoch);
			if (!_ready) {
				_readyAt = a_now;
			}
			_ready = true;
			_live = true;
		}
		// The connection is new (a fresh session: our join replay is coming again).
		void OnDisconnected() { _ready = false, _live = false; }
		// The connection is lost (not connected now): the ledger held here is shown again only after the next join's replay (Loaded).
		// Causer-less changes seen meanwhile are still told on the reconnect (`_ready` stands until the new connection).
		void OnConnectionLost() { _live = false; }
		// The ledger held here is this connection's, replayed (`ready`) and not lost since: what a load may show at once.
		[[nodiscard]] bool Live() const { return _live; }
		// This game is in a scope besides the shared world (its Realm party: kParty | id); 0 leaves it.
		void AcceptScope(std::uint32_t a_scope)
		{
			_scopes.clear();
			if (a_scope) {
				_scopes.insert(a_scope);
			}
		}
		// ... and one more (our own character's scope: our bounties), kept beside the party's
		void AlsoAcceptScope(std::uint32_t a_scope)
		{
			if (a_scope) {
				_scopes.insert(a_scope);
			}
		}

		struct Restore
		{
			Cls           cls;
			std::uint32_t subject;
			std::int32_t  value;
		};
		// Our changes the server never answered: undone to the ledger (no ledger: forgotten, the server's word comes later).
		std::vector<Restore> Expire(double a_now)
		{
			std::vector<Restore> out;
			for (auto& [k, s] : _subs) {
				if (s.pending && a_now >= s.pendingUntil) {
					s.pending = 0;
					++_stats.timedOut;
					if (s.haveLedger) {
						s.expect = s.ledger;
						out.push_back({ KeyCls(k), KeySubject(k), s.ledger });
					} else {
						s.known = false;
					}
				}
			}
			return out;
		}

		// We are connected again: our changes still in flight were (re)sent just now; their answer has kTimeout from here.
		void Refresh(double a_now)
		{
			for (auto& [k, s] : _subs) {
				if (s.pending) {
					s.pendingUntil = a_now + kTimeout;
				}
			}
		}

		[[nodiscard]] std::optional<std::int32_t> Ledger(Cls a_c, std::uint32_t a_subject) const
		{
			const auto it = _subs.find(Key(a_c, a_subject));
			return it != _subs.end() && it->second.haveLedger ? std::optional<std::int32_t>(it->second.ledger) : std::nullopt;
		}
		// (r1095) the ledger's `enable` of a subject when the server's own word set it and the ledger is this connection's; none otherwise.
		[[nodiscard]] std::optional<std::int32_t> ServerEnable(std::uint32_t a_subject) const
		{
			const auto it = _subs.find(Key(Cls::kEnable, a_subject));
			return _live && it != _subs.end() && it->second.haveLedger && it->second.serverEnable ? std::optional<std::int32_t>(it->second.ledger) : std::nullopt;
		}
		// 47ff6061: a local trigger can finish an earlier Enable after the server has sent Disable.
		// Observe ignores the old echo. Keep the current server value for that same interval even in a long-loaded cell.
		// (r902, a_keep: [Experimental] ServerEnableHoldKeep, default 1) for as long as that value stands, not only kApplyEcho: a game's own
		// script undoes a server-script enable long after it was told (probe-r880-rack-enable-hold, batch-1221-0546 on 3ce5b12c: the racks'
		// enable 1 told at 05:48:15, each game's own WeaponRack script disabled 000A0D67 24 s later; found by the 1 Hz enable poll and put back
		// only after the server's refusal, 1.41 s and 1.61 s wrong, limit 1.5). Held, the undo is seen the frame it happens and put back.
		[[nodiscard]] bool HoldServerEnable(std::uint32_t a_subject, std::int32_t a_want, double a_now, bool a_keep = false) const
		{
			const auto it = _subs.find(Key(Cls::kEnable, a_subject));
			if (!_live || it == _subs.end()) {
				return false;
			}
			const auto& s = it->second;
			return s.serverEnable && s.haveLedger && !s.pending && s.ledger == a_want && s.told == a_want &&
			       s.toldAt > 0.0 && a_now >= s.toldAt && (a_keep || a_now - s.toldAt < kApplyEcho);
		}
		[[nodiscard]] bool Pending(Cls a_c, std::uint32_t a_subject) const
		{
			const auto it = _subs.find(Key(a_c, a_subject));
			return it != _subs.end() && it->second.pending != 0;
		}
		[[nodiscard]] bool               Ready() const { return _ready; }
		// The ack: the highest fact sequence number of this run of the server applied here (and that run's epoch)
		[[nodiscard]] std::uint64_t      Acked() const { return _acked; }
		[[nodiscard]] std::uint32_t      ServerEpoch() const { return _epoch; }
		[[nodiscard]] const MirrorStats& Stats() const { return _stats; }
		template <class F>
		void ForEachLedger(F&& a_f) const
		{
			for (const auto& [k, s] : _subs) {
				if (s.haveLedger) {
					a_f(KeyCls(k), KeySubject(k), s.ledger);
				}
			}
		}

	private:
		// An NPC's own state, told by the game that saw it and never shown at once: undone by the ledger's value on a refusal (r1002). The other
		// classes with no undo are grants, counts and one-way facts.
		static bool ActorClass(Cls a_c) { return a_c == Cls::kFurn || a_c == Cls::kEquip || a_c == Cls::kHostile || a_c == Cls::kTarget; }

		struct Sub
		{
			std::uint32_t claimed{};     // (ActorClass) our last change told, not yet refused (its oseq)
			bool          known{};       // `expect` is meaningful
			std::int32_t  expect{};      // what the party has, as far as we know (the ledger, or our own change in flight)
			bool          serverEnable{};  // the accepted enable came from the server's scripts
			bool          haveLedger{};  // the server told us its value
			std::int32_t  ledger{};
			std::uint64_t sseq{};
			std::uint32_t pending{};  // our change in flight (its oseq), 0 none
			double        pendingUntil{};
			double        loadedAt{};
			std::int32_t  told{};    // the last value of the server's this game set out to show (Showing), and when
			double        toldAt{};
			std::int32_t  prevTold{};
			double        prevToldAt{};
		};
		void Epoch(std::uint32_t a_epoch)
		{
			if (a_epoch != _epoch) {
				// A restarted server (or another one): its sequence starts again and its join replay is the whole of its ledger, so what we held
				// from the old run is forgotten here (the server is the authority: a fact it no longer has is not a fact; a gym fresh start's wiped
				// campaign kept a disabled door 'the ledger's' in all three games until the next launch, batch-1107-0145). An own change in flight stays.
				_acked = 0;
				if (_epoch != 0) {
					for (auto it = _subs.begin(); it != _subs.end();) {
						if (it->second.pending) {
							it->second.sseq = 0;
							it->second.haveLedger = false;
							++it;
						} else {
							it = _subs.erase(it);
						}
					}
					++_stats.epochs;
				}
				_epoch = a_epoch;
			}
		}
		std::unordered_map<std::uint64_t, Sub> _subs;
		std::uint32_t                          _oseq;
		std::uint32_t                          _epoch{ 0 };
		std::uint64_t                          _acked{ 0 };
		std::uint32_t                          _scope{ kShared };  // (one scope per mirror in this build; instances: one per cell, later)
		std::unordered_set<std::uint32_t>      _scopes;            // other scopes this game applies too (its Realm party's)
		bool                                   _ready{ false };
		bool                                   _live{ false };  // (Loaded: `ready` heard on this connection, not lost since)
		double                                 _readyAt{ 0.0 };
		MirrorStats                            _stats;
	};
}
