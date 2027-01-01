#pragma once
// (r1012, class AA; [Experimental] RefuseOwnMade) A character this game made for itself, which the server never made: put away, so no screen
// shows it. Engine-free: client/test/own_made_rules_test.cpp.
//
// Where they come from (build 460b's 92 logs against the start saves' bytes, out/reports/r1012): every FF id the games held with "the server
// has not named it" is in that game's own start save, made by its engine before the session: each save has its own Hunter and Dog (WEJS21's
// aliases 52 and 39) in its own place, and its own Helgen people (MQ101's created aliases 18, 20, 47, 179) that no alias holds any more. The
// client held each standing for ever, on one screen only.
//
// The rule asks who can still need it. A quest running here that has it in an alias keeps it (held, said, and the gym's bar fails on it: the
// server owes it), unless that quest is a world encounter (the server makes its own encounters' people). One no alias holds is put away, unless
// a main quest that makes such people is still to come or runs (it may be between its making and its alias). Disabled, never deleted, and
// shown again when the player leaves co-op.
//
// (r1030, class AI; [Experimental] OwnMadeServerWord, OwnMadeByList) Whether a quest may still need one is the SERVER's word, not this game's own
// copy of the quest. Build 463, spawn-check: Freya's save held MQ101's Headsman, Priestess and two Thalmor soldiers, on her screen alone, with
// MQ101 over on the server and in her save. Three faults: CommonLib's IsRunning() is true of a stopped quest ("not stopping, nothing to
// promote"), so MQ101 "ran here"; the Headsman's base is flagged unique, which held him whatever the quests said; and a rolled base was given to
// the first leveled maker in form order (the Companions' CR01, whose list has only animals). Now: a quest the server has over (its word,
// `shieldkin.story over`) makes nothing and holds nobody; who a rolled one was made from is read from the engine's own record of the roll.

//
// (r1043, class AY; [Experimental] OwnMadeExtra) A quest the server RUNS may hold a leftover too. Build 467, stall-mq101-368-soldiers: Freya's
// game still had a save with MQ101 over (1000) when it joined a server at MQ101 300. The server named its two Thalmor soldiers and its Priestess
// (FD000000@0003372B.18, .20, .179) and said each is off (`enable 0`). Her game's MQ101 had ended, so its aliases were empty and nothing here was
// their body (a body is found by the alias alone); her save's own three stood in no alias, and were held for ever because "the server runs it".
// A quest that starts here makes its people anew and never takes such a one back. So one in no alias, every maker of which has the server's own
// character with nothing missing on this screen (off or dead there, or its body is here), is one too many: put away. If one of them stands on
// the server and has no body here, this one is held as before and the fault is said.

//
// (r1060, class BT; [Experimental] OwnMadeAwaitsWord, NewServerNewStages) Whose word it is. Quick build 469a, lever-pull: the server was restarted, the
// game loaded its save with no server there (05:28:55), and at 05:28:57 judged its characters by the words of the server BEFORE: "the server has
// MQ101 at stage 160", so Freya's Headsman was held; the new server, MQ101 over, answered at 05:29:13. One scene earlier the same fault went the other
// way: the server's own Headsman was put away on the old "over". Now a word ends with its link. While none stands, one of this game's own making is
// put away (disabled, on no screen), whatever quest may need it, and judged the moment this server's word is here: shown again if the story needs it.

#include <cstddef>
#include <cstdint>
#include <map>
#include <optional>
#include <set>
#include <string_view>
#include <vector>

namespace shieldkin::ownmade
{
	// A loading save fills the quests' aliases, a script's PlaceAtMe is taken by its next line: decided only after this long loaded here.
	inline constexpr double kGrace = 2.0;
	inline constexpr double kAgain = 5.0;  // (one held is judged again this often: the quest that needed it may be over)

	struct Seen
	{
		bool runtime{};           // its form id is a run-time one (FF)
		bool named{};             // the server's, a copy of a networked spawn, or announced by this game
		bool ourOwn{};            // our player, or a player's body
		bool dead{};              // (a corpse runs nothing: not this rule's)
		bool playerCommanded{};   // a player's summon or thrall
		bool kept{};              // a follower, an NPC's summon, no base: never put away
		bool unique{};            // its base is unique or essential: never put away, unless overMade
		bool overMade{};          // (r1030) a quest the server has over makes its base, and no quest that still may make it does
		bool questHolds{};        // a quest running here, not a world encounter, has it in an alias
		bool encounterHolds{};    // a world encounter running here has it in an alias
		bool storyMakes{};        // a quest that still can makes actors of its base (StillMakes), or it is a mount (a player's horse may be one)
		bool extra{};             // (r1043) the server has its own of every character this one may be, and none lacks a body here (ExtraOf)
		bool awaitsWord{};        // (r1060) no word of the server's stands (ServerWords::Awaits): what the quests need is not known
		bool mount{};             // (r1060) a player's horse may be one: never put away unasked
	};

	// (r1124, 12-29; [Experimental] OwnMadeFoundAlias) Whether a running quest's alias that has one held here keeps it (Seen::questHolds). An alias that
	// only FOUND it (its conditions, near an alias, the story event, an external alias, a script's ForceRefTo) does not: a game's own search takes
	// whoever stands there, and the server's story, which runs the quest, searched among its own. Leg 03 of batch-1229-1129: Freya's save has a
	// Hunter of WEJS21's that no quest holds (FF00083D, rolled from 0004E50A); WIChangeLocation01 000350F4 "Player Naked" took it for its spectator
	// (alias 1, found by conditions), and it stood on Freya's screen alone; the other two games had put theirs away. Default-deny, two keep it:
	// a_creates: the alias is one that creates its character (ALCO), so the story made it here: the server owes its own (held, never run, and said);
	// a_serverNames: the server's list names a character of its story by this very alias (`FORM@QUEST.ALIAS`): this one may be its body.
	// a_heard: the server's word stands (`story over`); with none, or the gate off: any alias keeps it, as before.
	constexpr bool AliasKeeps(bool a_gate, bool a_heard, bool a_creates, bool a_serverNames) { return !a_gate || !a_heard || a_creates || a_serverNames; }

	enum class Fate
	{
		kNotOurs,    // not this rule's: the server's, a player's, dead, a placed reference
		kWait,       // within the grace
		kHeld,       // the story may need it: held standing and said (a server bug to fix, never removed)
		kEncounter,  // put away: a world encounter's, and the server makes its own
		kLeftover,   // put away: nothing running here has it
		kExtra,      // (r1043) put away: the server has its own of it, off, or with its body here
		kNoWord,     // (r1060) put away until the server's word is here, then judged
	};

	constexpr Fate Decide(bool a_gate, bool a_session, const Seen& a_s, double a_heldFor)
	{
		if (!a_gate || !a_session || !a_s.runtime || a_s.named || a_s.ourOwn || a_s.dead || a_s.playerCommanded) {
			return Fate::kNotOurs;
		}
		if (a_heldFor < kGrace) {
			return Fate::kWait;
		}
		if (a_s.awaitsWord && !a_s.kept && !a_s.mount) {
			return a_s.encounterHolds ? Fate::kEncounter : Fate::kNoWord;
		}
		if (a_s.kept || a_s.questHolds || (a_s.unique && !a_s.overMade && !a_s.extra)) {
			return Fate::kHeld;
		}
		if (a_s.encounterHolds) {
			return Fate::kEncounter;
		}
		if (a_s.extra) {
			return Fate::kExtra;
		}
		return a_s.storyMakes ? Fate::kHeld : Fate::kLeftover;
	}

	constexpr bool PutsAway(Fate a_f) { return a_f == Fate::kEncounter || a_f == Fate::kLeftover || a_f == Fate::kExtra || a_f == Fate::kNoWord; }

	// Whether a quest (never a world encounter) may still make its people: it runs, or it is a main quest that is not over yet (completed, or
	// it already ran and runs no more) here and on the server. a_serverElsewhere: the server has it at another stage than this game (460b: the server
	// at MQ101 80 while the save still loaded here had it at 1000): the server's word counts, it is not over.
	constexpr bool StillMakes(bool a_mainQuest, bool a_running, bool a_completed, bool a_alreadyRan, bool a_serverElsewhere)
	{
		return a_running || (a_mainQuest && (a_serverElsewhere || (!a_completed && !a_alreadyRan)));
	}

	// (r1030) What the server says of a quest. kUnsaid: no word (an older server, SK_QUESTS_OVER_TOLD=0, or our gate off): StillMakes as before.
	enum class ServerHas
	{
		kUnsaid,
		kOver,     // it ran there and stopped, or completed
		kAtStage,  // its ledger has it at a stage, and it is not over
		kNoWord,   // neither: the server never started it (or runs it at no stage)
	};
	constexpr ServerHas ServerSays(bool a_gate, bool a_heard, bool a_over, bool a_atStage)
	{
		return !a_gate || !a_heard ? ServerHas::kUnsaid : a_over ? ServerHas::kOver : a_atStage ? ServerHas::kAtStage : ServerHas::kNoWord;
	}

	// This game's own copy of a quest.
	struct Copy
	{
		bool mainQuest{};
		bool looksRunning{};  // CommonLib's IsRunning() || IsStarting(): true of a stopped quest too (kUnsaid only, as before)
		bool runs{};          // enabled and not stopping (or starting): it runs
		bool completed{};
		bool alreadyRan{};
		bool elsewhere{};     // the server's ledger has it at another stage than this game
	};

	// Why a quest may still make its people; kNo: it may not.
	enum class May
	{
		kNo,
		kServerRuns,  // the server has it at a stage: also when this game has it stopped (the server put back to MQ101 80)
		kRunsHere,
		kElsewhere,
		kToCome,      // a main quest neither completed nor run
	};
	constexpr May MayMake(ServerHas a_server, const Copy& a_c)
	{
		switch (a_server) {
		case ServerHas::kOver:
			return May::kNo;
		case ServerHas::kAtStage:
			return May::kServerRuns;
		case ServerHas::kNoWord:
			return a_c.runs ? May::kRunsHere : a_c.mainQuest && !a_c.completed && !a_c.alreadyRan ? May::kToCome : May::kNo;
		case ServerHas::kUnsaid:
			break;
		}
		if (!StillMakes(a_c.mainQuest, a_c.looksRunning, a_c.completed, a_c.alreadyRan, a_c.elsewhere)) {
			return May::kNo;
		}
		return a_c.looksRunning ? May::kRunsHere : a_c.elsewhere ? May::kElsewhere : May::kToCome;
	}
	constexpr std::string_view Say(May a_m)
	{
		switch (a_m) {
		case May::kServerRuns: return "the server runs it";
		case May::kRunsHere:   return "it runs here";
		case May::kElsewhere:  return "the server has it at another stage";
		case May::kToCome:     return "a main quest, not completed and never ran";
		case May::kNo:         break;
		}
		return "over";
	}

	// Who a character was made from. The engine keeps it: its leveled resolve gives the reference a generated base (FF......) and sets
	// ExtraLeveledCreature{ originalBase = the base it was placed with, templateBase = the NPC_ rolled } (docs/re/LEVELED.md, +02B8F10; CommonLibSSE
	// RE/E/ExtraLeveledCreature.h +10, +18), saved with the reference (change flag 0x40000: both of Freya's soldiers have it, original 000467B8).
	struct Origin
	{
		std::uint32_t base{};      // the base it has now
		std::uint32_t original{};  // ExtraLeveledCreature's; 0: it has none
		std::uint32_t rolled{};
		constexpr bool Generated() const { return base == 0 || base >= 0xFF000000u; }
		constexpr bool Known() const { return !Generated() || original != 0; }
		constexpr bool Is(std::uint32_t a_form) const { return a_form != 0 && (a_form == original || a_form == rolled || (!Generated() && a_form == base)); }
	};

	// A created alias's object may have made it. An NPC_: it is that one. A leveled list: one of the origin's forms is in it, through nested
	// lists. No record of the roll (not Known): any maker may be its own, so it is held, never guessed at.
	enum class Made
	{
		kNo,
		kExact,
		kInList,
		kUnknown,
	};
	constexpr Made MadeBy(const Origin& a_o, std::uint32_t a_object, bool a_list, bool a_inList)
	{
		if (a_object == 0) {
			return Made::kNo;
		}
		return !a_o.Known() ? Made::kUnknown : a_o.Is(a_object) ? Made::kExact : a_list && a_inList ? Made::kInList : Made::kNo;
	}
	// OwnMadeByList 0, as before: its base, or any leveled maker for a generated one.
	constexpr Made MadeByBefore(const Origin& a_o, std::uint32_t a_object, bool a_list)
	{
		return a_object != 0 && a_object == a_o.base ? Made::kExact : a_o.Generated() && a_list ? Made::kUnknown : Made::kNo;
	}
	constexpr std::string_view Say(Made a_m)
	{
		switch (a_m) {
		case Made::kExact:   return "makes this very character";
		case Made::kInList:  return "makes one from a leveled list that has it";
		case Made::kUnknown: return "makes such actors, and what this one was rolled from is not known";
		case Made::kNo:      break;
		}
		return "does not make it";
	}

	// (r1043) A created alias that may have made one held here (the quests that still may make it: MayMake).
	struct Maker
	{
		std::uint32_t quest{};  // the server's id of it
		std::int32_t  alias{ -1 };
		bool          sure{};   // its record says so (kExact, kInList), not kUnknown
	};
	// A main quest still to come has never run, here or there: it made nobody yet, and makes its own when it starts.
	constexpr bool CanHaveMade(May a_m) { return a_m != May::kNo && a_m != May::kToCome; }

	// What the server has of the character of one alias, by its own words: its list (`FORM@QUEST.ALIAS`) and its ledger.
	enum class Theirs
	{
		kUnnamed,  // it names none: this one may be what it owes
		kUnsaid,   // named, and its `enable` fact has not come (the list and the facts come in either order)
		kOff,      // disabled or dead there: this screen owes nobody standing
		kBody,     // it stands, and its body is here: another actor
		kMissing,  // it stands, and nothing here is its body
	};
	// a_enable, a_death: the ledger's values, -1: none. a_body: another actor here is its body.
	constexpr Theirs TheirsOf(bool a_named, std::int32_t a_enable, std::int32_t a_death, bool a_body)
	{
		return !a_named ? Theirs::kUnnamed : a_enable == 0 || a_death > 0 ? Theirs::kOff : a_body ? Theirs::kBody : a_enable < 0 ? Theirs::kUnsaid : Theirs::kMissing;
	}

	enum class Extra
	{
		kNo,
		kWait,  // a fact is still to come: asked again soon, kWordWait at most
		kYes,
	};
	inline constexpr double kWordWait = 5.0;
	inline constexpr double kWordAgain = 0.25;
	// a_theirs(maker) -> Theirs. No maker known, or one only guessed at: kNo, never a guess towards putting away.
	template <class Ask>
	Extra ExtraOf(bool a_gate, const std::vector<Maker>& a_makers, const Ask& a_theirs)
	{
		if (!a_gate || a_makers.empty()) {
			return Extra::kNo;
		}
		auto out = Extra::kYes;
		for (const auto& m : a_makers) {
			const auto t = m.sure ? a_theirs(m) : Theirs::kUnnamed;
			if (t == Theirs::kUnnamed || t == Theirs::kMissing) {
				return Extra::kNo;
			}
			if (t == Theirs::kUnsaid) {
				out = Extra::kWait;
			}
		}
		return out;
	}
	// Whether to ask again before deciding. a_since: seconds since it was first asked.
	constexpr bool WaitsForWord(Extra a_e, double a_since) { return a_e == Extra::kWait && a_since < kWordWait; }

	// Whether a leveled list has one of the origin's forms, through nested lists. a_each(list, visit): calls visit(form, isList) for each entry
	// until it answers true. Bounded, and a list met twice (a loop in a mod's data) is read once.
	template <class Each>
	bool InList(const Origin& a_o, std::uint32_t a_list, const Each& a_each, std::set<std::uint32_t>& a_seen)
	{
		if (a_seen.size() >= 512 || !a_seen.insert(a_list).second) {
			return false;
		}
		bool found = false;
		a_each(a_list, [&](std::uint32_t a_form, bool a_isList) {
			found = a_o.Is(a_form) || (a_isList && InList(a_o, a_form, a_each, a_seen));
			return found;
		});
		return found;
	}

	// `shieldkin.story over`: `<n> <QUEST> ...`, the quests with created characters the server has over, whole each time. nullopt: not such a line
	// (its count is not its forms'): not taken, the last one stands.
	inline std::optional<std::set<std::uint32_t>> ParseOver(std::string_view a_payload)
	{
		std::set<std::uint32_t>    out;
		std::optional<std::size_t> n;
		std::size_t                got = 0;
		while (!a_payload.empty()) {
			const auto end = a_payload.find(' ');
			const auto w = a_payload.substr(0, end);
			a_payload = end == std::string_view::npos ? std::string_view{} : a_payload.substr(end + 1);
			if (w.empty() || w.size() > 8) {
				return std::nullopt;
			}
			std::uint32_t v = 0;
			for (const char c : w) {
				const int d = c >= '0' && c <= '9' ? c - '0' : n && c >= 'A' && c <= 'F' ? c - 'A' + 10 : n && c >= 'a' && c <= 'f' ? c - 'a' + 10 : -1;
				if (d < 0) {
					return std::nullopt;
				}
				v = v * (n ? 16u : 10u) + static_cast<std::uint32_t>(d);
			}
			if (!n) {
				n = v;
			} else {
				out.insert(v);
				++got;
			}
		}
		return n && *n == got ? std::optional(std::move(out)) : std::nullopt;
	}

	// (r1060) What the server said of its story, and whether that still stands. Not locked: Story.cpp's g_lock.
	inline constexpr double kWordSettle = 0.5;  // (its list of characters and their facts come within 0.1 s of the word, in any order)
	class ServerWords
	{
	public:
		// The link is gone. The stages stay: a resumed session goes on with them (Quests.cpp follows them), and who judges asks Awaits first.
		void LinkLost(bool a_gate)
		{
			_link = false;
			if (a_gate) {
				_over.reset();
			}
		}
		// A server took this game in, before anything else it says. a_newStages: NewServerNewStages.
		void Welcome(bool a_resumed, bool a_newStages, double a_now)
		{
			_link = true;
			_at = a_now;
			_over.reset();
			if (!a_resumed && a_newStages) {
				_stages.clear();
			}
		}
		void Over(std::set<std::uint32_t> a_set, double a_now)
		{
			if (!_over) {
				_at = a_now;  // (the first since the welcome; one told again asks for no new wait)
			}
			_over = std::move(a_set);
			++_heard;
		}
		void Stage(std::uint32_t a_quest, std::uint16_t a_stage) { _stages[a_quest] = a_stage; }

		// No word stands: no link, or this server has not spoken yet (kWordWait at most: an older one never does, and is judged without, as before).
		bool Awaits(bool a_gate, double a_now) const { return a_gate && (!_link || a_now - _at < (_over ? kWordSettle : kWordWait)); }

		const std::optional<std::set<std::uint32_t>>& Over() const { return _over; }
		const std::map<std::uint32_t, std::uint16_t>& Stages() const { return _stages; }
		std::uint32_t                                 Heard() const { return _heard; }

	private:
		std::map<std::uint32_t, std::uint16_t> _stages;
		std::optional<std::set<std::uint32_t>> _over;
		std::uint32_t                          _heard{};
		double                                 _at{};  // the welcome, then its first word
		bool                                   _link{};
	};

	// (r1060) Whether one held is judged now. a_judged: held this long when last judged, -1 never; a_byWord: a word stood then; a_newWord: the server
	// has spoken since. One held by a word is not touched while the link is down (a short loss changes nothing on this screen).
	constexpr bool JudgeNow(double a_heldFor, double a_judged, bool a_byWord, bool a_awaits, bool a_newWord)
	{
		if (a_heldFor < kGrace || (a_awaits && a_byWord)) {
			return false;
		}
		return a_judged < 0.0 || a_newWord || a_heldFor - a_judged >= kAgain;
	}

	// (r1030) One put away because the server had its quest over, and now it has not (the server put back to an earlier stage): this game's
	// story may need it again, so it is shown again and judged anew.
	constexpr bool ShownForQuest(std::uint32_t a_overQuest, bool a_heard, bool a_stillOver) { return a_overQuest != 0 && a_heard && !a_stillOver; }

	// Put away here before, and the player has left co-op: this game's again. a_sameBase: the id still names that character.
	constexpr bool ShownAgain(bool a_leftCoop, bool a_sameBase, bool a_disabled) { return a_leftCoop && a_sameBase && a_disabled; }
}
