#pragma once

// The shieldkin.dlg answers a game receives (server-rs/src/talk.rs), parsed. No engine types: the parsing is checked without a game
// (client/test/TalkWireTests.cpp).
//   ready ""                                   (to a joining game: this server decides conversations)
//   talking "<npc> <conv> <holder id>[ @<quest>.<alias>]"  (to all: the NPC is in this conversation; @: a person the story made at run
//                                              time, each game's own copy found in that quest alias, round 149)
//   line "<conv> <step> <npc> <topic> <info>[ v<vote>]"  (to all: the NPC says this line; v: the party voted it)
//   menu "<conv> <step> <topic>:<info>[:h][:v] ..." (to the talker and a party conversation's participants; :v = choosing it opens a party vote)
//   voting "<seq> <conv> <vote id>"            (to the chooser: the line is put to the party's vote, nothing said yet)
//   end "<conv> <npc>"                         (to all: over)
//   busy "<seq> <npc> <holder id>"  |  refused "<seq> <why>"   (to the asker)
// Form ids are the server's (hex), counts decimal.

#include <cstdint>
#include <map>
#include <optional>
#include <set>
#include <sstream>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

namespace shieldkin::talk::wire
{
	enum class Kind
	{
		Ready,
		Talking,
		Line,
		Menu,
		End,
		Busy,
		Refused,
		Voting
	};

	struct Msg
	{
		Kind          kind{};
		std::uint32_t conv{}, step{}, npc{}, topic{}, info{}, seq{}, vote{};
		std::uint16_t holder{};
		std::uint32_t aliasQuest{};  // talking: the person's quest alias (server quest id, alias id), when the story made it at run time
		std::int32_t  alias{ -1 };
		std::string   why;
		std::vector<std::pair<std::uint32_t, std::uint32_t>> items;  // menu: (topic, info), in the menu's order
		std::vector<bool> hidden;                                     // menu: the entry is said without being shown (:h)
		std::vector<bool> voted;                                      // menu: choosing the entry opens a party vote (:v)
	};

	namespace detail
	{
		inline bool Hex(std::string_view a_s, std::uint32_t& a_out)
		{
			if (a_s.empty() || a_s.size() > 8) {
				return false;
			}
			std::uint32_t v = 0;
			for (char c : a_s) {
				v <<= 4;
				if (c >= '0' && c <= '9') {
					v |= static_cast<std::uint32_t>(c - '0');
				} else if (c >= 'a' && c <= 'f') {
					v |= static_cast<std::uint32_t>(c - 'a' + 10);
				} else if (c >= 'A' && c <= 'F') {
					v |= static_cast<std::uint32_t>(c - 'A' + 10);
				} else {
					return false;
				}
			}
			a_out = v;
			return true;
		}

		inline bool Dec(std::string_view a_s, std::uint32_t& a_out)
		{
			if (a_s.empty() || a_s.size() > 10) {
				return false;
			}
			std::uint64_t v = 0;
			for (char c : a_s) {
				if (c < '0' || c > '9') {
					return false;
				}
				v = v * 10 + static_cast<std::uint64_t>(c - '0');
			}
			if (v > 0xFFFFFFFFull) {
				return false;
			}
			a_out = static_cast<std::uint32_t>(v);
			return true;
		}

		inline std::vector<std::string> Words(const std::string& a_s)
		{
			std::vector<std::string> out;
			std::istringstream       in(a_s);
			for (std::string w; in >> w;) {
				out.push_back(w);
			}
			return out;
		}
	}

	inline std::optional<Msg> Parse(std::string_view a_name, const std::string& a_payload)
	{
		using detail::Dec;
		using detail::Hex;
		const auto w = detail::Words(a_payload);
		Msg        m;
		std::uint32_t h = 0;
		if (a_name == "ready") {
			m.kind = Kind::Ready;
			return m;
		}
		if (a_name == "talking" && (w.size() == 3 || w.size() == 4) && Hex(w[0], m.npc) && Dec(w[1], m.conv) && Dec(w[2], h) && h <= 0xFFFF) {
			if (w.size() == 4) {
				// (mq-run round 149) "@QQQQQQQQ.N": a person the story made at run time, named by its quest alias (each game's own copy)
				const std::string_view a = w[3];
				const auto             dot = a.find('.');
				std::uint32_t          al = 0;
				if (a.size() < 4 || a[0] != '@' || dot == std::string_view::npos || !Hex(a.substr(1, dot - 1), m.aliasQuest) ||
					!Dec(a.substr(dot + 1), al) || al > 0xFFFF) {
					return std::nullopt;
				}
				m.alias = static_cast<std::int32_t>(al);
			}
			m.kind = Kind::Talking, m.holder = static_cast<std::uint16_t>(h);
			return m;
		}
		if (a_name == "line" && (w.size() == 5 || (w.size() == 6 && w[5].size() > 1 && w[5][0] == 'v' && Dec(std::string_view(w[5]).substr(1), m.vote))) &&
			Dec(w[0], m.conv) && Dec(w[1], m.step) && Hex(w[2], m.npc) && Hex(w[3], m.topic) && Hex(w[4], m.info)) {
			m.kind = Kind::Line;  // (vote: the party voted this line)
			return m;
		}
		if (a_name == "menu" && w.size() >= 2 && Dec(w[0], m.conv) && Dec(w[1], m.step)) {
			m.kind = Kind::Menu;
			for (std::size_t i = 2; i < w.size(); ++i) {
				const std::string_view e = w[i];
				const auto             c1 = e.find(':');
				if (c1 == std::string_view::npos) {
					return std::nullopt;
				}
				const auto rest = e.substr(c1 + 1);
				const auto c2 = rest.find(':');
				std::uint32_t topic = 0, info = 0;
				if (!Hex(e.substr(0, c1), topic) || !Hex(rest.substr(0, c2), info)) {
					return std::nullopt;
				}
				const auto marks = c2 == std::string_view::npos ? std::string_view() : rest.substr(c2 + 1);
				if (marks != "" && marks != "h" && marks != "v" && marks != "h:v") {
					return std::nullopt;
				}
				m.items.emplace_back(topic, info);
				m.hidden.push_back(marks.starts_with("h"));
				m.voted.push_back(marks.ends_with("v"));
			}
			return m;
		}
		if (a_name == "end" && w.size() == 2 && Dec(w[0], m.conv) && Hex(w[1], m.npc)) {
			m.kind = Kind::End;
			return m;
		}
		if (a_name == "busy" && w.size() == 3 && Dec(w[0], m.seq) && Hex(w[1], m.npc) && Dec(w[2], h) && h <= 0xFFFF) {
			m.kind = Kind::Busy, m.holder = static_cast<std::uint16_t>(h);
			return m;
		}
		if (a_name == "voting" && w.size() == 3 && Dec(w[0], m.seq) && Dec(w[1], m.conv) && Dec(w[2], m.vote)) {
			m.kind = Kind::Voting;
			return m;
		}
		if (a_name == "refused" && w.size() == 2 && Dec(w[0], m.seq)) {
			m.kind = Kind::Refused, m.why = w[1];
			return m;
		}
		return std::nullopt;
	}

	// The info the server's dialogue gives a topic the engine is about to show or say for a speaker (Talk.cpp's PickThunk; no engine types):
	//   a_conv: a live conversation of the server's with this speaker; a_ours: this game holds it (the talker); a_menu / a_lines: its newest
	//   menu and the lines the server sent (topic -> info); a_said: a line said here for another player's conversation, still kept (0: none).
	// -> nullopt: not the server's (the engine picks as it always would); 0: the server's, and this topic has nothing (not shown, not said);
	//    else the server's info.
	// Our own conversation shows and says only what its server menu and lines hold. The read-along memory (`said`, kept 15 s for a line the
	// NPC says here a frame or more later) is for another player's conversation: taken first in our own, a line the party had just said (used
	// up by Say Once) came back onto the next talker's menu, the server never chose it, and the engine said it on that one screen only
	// (batch-1108-1125: Freya clicked 0001F80E 10 s after Bjorn's conversation said it; batch-1108-1403: Freya clicked 000153B3 and 000153B6,
	// "not on the server's menu").
	inline std::optional<std::uint32_t> PickInfo(bool a_conv, bool a_ours, const std::map<std::uint32_t, std::uint32_t>& a_menu,
		const std::map<std::uint32_t, std::uint32_t>& a_lines, std::uint32_t a_topic, std::uint32_t a_said)
	{
		const auto fromConv = [&]() -> std::uint32_t {
			if (const auto it = a_menu.find(a_topic); it != a_menu.end()) {
				return it->second;
			}
			if (const auto jt = a_lines.find(a_topic); jt != a_lines.end()) {
				return jt->second;
			}
			return 0;
		};
		if (a_conv && a_ours) {
			return fromConv();
		}
		if (a_said) {
			return a_said;
		}
		if (a_conv) {
			return fromConv();
		}
		return std::nullopt;
	}

	// A click on a line of our open menu (Talk.cpp's SelectThunk, in the TopicClicked callback 0x8A1A50; no engine types). `a_ours`: our
	// conversation with the speaker, and the line's topic is known; `a_replay`: it is the party's line being selected now; `a_voting`: our
	// choice is with the party's vote; `a_hasMenu` / `a_onMenu`: the server sent a menu, and it holds this topic; `a_voted`: the party
	// votes on it; `a_chose`: our last choice is not answered yet.
	enum class Click
	{
		Engine,      // the engine selects it (then `choose` is sent for a menu line)
		PartyLine,   // the party's line: selected here, no `choose`
		HoldVoting,  // held: the party is still voting
		HoldStale,   // held: an older step's line the server's menu does not hold
		HoldVote,    // held: put to the party's vote (`choose`); said when the party's line comes back
		HoldOwn,     // held: this game's own dialogue with a server-run person (no conversation of ours on the server): never said here
	};
	// a_serverOwn ([Experimental] OwnDialogueHold, mq-run round 74): the speaker is a person the server runs the dialogue of (the server's talk
	// is up, the person is not a player's body) and this game holds no conversation with them on the server. A click there is the engine's
	// own pick: its info's fragments would run in this game alone and set the story around the server. Leg 6 (batch-1128-0715, efd9878c):
	// the host's own Dialogue Menu with Iddra while the server's conversation 6 was Freya's; its click ran info 000C81D8 here and MQ106 72
	// came by the host's report. A read-along menu (another player's conversation) is read-only here too.
	// a_replay (the party's line, selected by our own replay: Talk.cpp g_replay) goes first, even when the conversation is gone here: a
	// party line that ends the conversation (a Goodbye: MQ106DelphineIntroExclusiveA3 000328EE) comes with the server's `end`, which drops
	// the conversation before the replay's click reaches the menu. Held as HoldOwn (round 74), the goodbye was never said, the menu was hidden
	// mid-line, and this engine opened no Dialogue Menu with Delphine again: every later conversation was granted, never opened, and left
	// after 6 s, 22 times (mq-run round 80; leg 6 on 58435c3c, batch-1128-1516: MQ106 stuck at 40).
	inline Click OnClick(bool a_ours, bool a_replay, bool a_voting, bool a_hasMenu, bool a_onMenu, bool a_voted, bool a_chose, bool a_serverOwn = false)
	{
		if (a_replay) {
			return Click::PartyLine;
		}
		if (!a_ours) {
			return a_serverOwn ? Click::HoldOwn : Click::Engine;
		}
		if (a_voting) {
			return Click::HoldVoting;
		}
		if (a_hasMenu && !a_onMenu) {
			return Click::HoldStale;
		}
		if (a_voted && a_onMenu && !a_chose) {
			return Click::HoldVote;
		}
		return Click::Engine;
	}

	// A held click also clears the manager's selected line (MenuTopicManager +0x18). The callback calls SelectResponseAt (0x574BF0, the
	// hook) and then, whatever it returned, 0x575E50(manager, 0, 0): that says the selected node's line (its info's TopicInfo, 0x3A26C0)
	// and moves the conversation on from it. Held with the node still set, it said the PREVIOUS pick's line again on this one screen and
	// the engine went on from that line: every party conversation's second pick (the first's node still set) found the old line and no
	// new list (batch-1109-0040/0709/1517: "not on the server's menu", "still greeting"). With the node null, 0x575E50 does nothing (its
	// first test).
	inline bool ClearsSelection(Click a_c) { return a_c == Click::HoldVoting || a_c == Click::HoldStale || a_c == Click::HoldVote || a_c == Click::HoldOwn; }

	// A Dialogue Menu open in this game: is it the engine's own with a server-run person ([Experimental] OwnDialogueHold, mq-run round 74)?
	// Every conversation the server runs is known here before its menu opens (our `talking`, a read-along's, a forced greet's), and an
	// Activate of ours waiting on the server is held; a menu with none of those is the engine's own (a use that went past the talk hook):
	// closed, so neither its greeting's nor a pick's fragments run in this game alone.
	inline bool EngineOwnMenu(bool a_armed, bool a_serverPerson, bool a_conversationKnown, bool a_heldForIt)
	{
		return a_armed && a_serverPerson && !a_conversationKnown && !a_heldForIt;
	}

	// A `talking` for a conversation id this game still holds an entry for: is it a new conversation (the old entry dropped first)? The
	// server numbers conversations from 1 again whenever it starts (the gym's fresh start restarts it every scene), and a conversation
	// read along here whose `end` never came (the scene was cut) stays in the table. Its applied steps and its newer menu step then
	// swallowed the new conversation's line and menu as "a repeat" and "an older menu, late": the engine never opened, no line was
	// chosen, no vote opened (batch-1110-0631 stall-mq202-130-talk: Freya's conversation 1 with Esbern, after Malborn's conversation 1
	// read along in the scene before). The same NPC is the same conversation (each re-ask is answered `talking` again).
	inline bool NewConversation(bool a_known, std::uint32_t a_knownNpc, std::uint32_t a_npc)
	{
		return a_known && a_knownNpc != 0 && a_npc != 0 && a_knownNpc != a_npc;
	}

	// The party's line in our own open conversation (Talk.cpp Update): how this game says it. The engine's menu is built once a line,
	// from that line's choices, and does not always hold the line the party then voted for: the server's next menu can carry lines the
	// engine's list never got (stall-mq106-160-talk, batch-1117-1558: MQ201DelphineIntroA4 0003B48C and A3 0003B48E, "menu line -1").
	// Said by the NPC alone (Say), our menu kept the step before: every pick after it was "not on the server's menu", the bot left after
	// ~55 s and the server's conversation started again from the greeting, twice in one scene (the four minutes and the FAIL). Now the
	// topic is added to our menu by the engine's own add (MenuTopicManager +0x5775E0, SE 34476, the picker giving the server's line) and
	// selected there, so the engine says it in the conversation and builds the next list from its choices.
	enum class Replay
	{
		Select,         // on our menu: selected as a click
		AddThenSelect,  // not on it: added by the engine's add, then selected
		SayHere,        // no menu open (or not ours, or the add unavailable): the NPC says it as to anyone
	};
	// (r1088, 12-27, [Experimental] GoodbyeSaid) Is a conversation the server has ended still kept this frame? The party's goodbye ends the
	// conversation, so its line and the `end` come in one go while the vote's box is still up. The line waits for the box (Replay), and the
	// ended conversation was forgotten at the end of that same frame: the next frame found neither it nor a menu line for it ("menu line -1"),
	// so nobody said the goodbye and the holder's menu stayed open (build 472, stall-mq106-35-goodbye: 000328EE, 16:36:20.467 to .484). Kept
	// until its line has been handled; the wait for the box has its own bound (Talk.cpp kReplayWait).
	inline bool KeepsEnded(bool a_gate, bool a_lineWaitsHere) { return a_gate && a_lineWaitsHere; }

	// (r1092, 12-27, [Experimental] TalkOverLastLine) Must the manager's last speaker be forgotten before our granted conversation opens?
	// A menu closed while its NPC still speaks leaves the NPC the manager's lastSpeaker (+0x6C) until that voice ends (+0x576C80). The
	// engine's Activate (+0x370510) of the last speaker opens no conversation: it queues one (+0x665E30, high+0x464) and puts the menu
	// up empty (+0xB1); the actor's process update starts it when the line is over. A server person's update is not run here and the queue
	// is dropped (PuppetQueuedTalkDropped), so the menu stayed up empty for good (build dev474a, stall-mq106-35-goodbye: conversation 11,
	// 22:42:13 to the scene's end). Forgotten, the Activate opens the server's conversation, over the old line, as any other.
	inline bool ForgetsLastSpeaker(bool a_gate, bool a_serverPerson, std::uint32_t a_lastSpeaker, std::uint32_t a_target)
	{
		return a_gate && a_serverPerson && a_target != 0 && a_lastSpeaker == a_target;
	}

	inline Replay ReplayRule(bool a_open, bool a_ours, int a_index, bool a_canAdd)
	{
		if (!a_open || !a_ours) {
			return Replay::SayHere;
		}
		if (a_index >= 0) {
			return Replay::Select;
		}
		return a_canAdd ? Replay::AddThenSelect : Replay::SayHere;
	}

	// (mq-run round 225) The speaker's own branch (Actor::exclusiveBranch, vfunc 0x4D) is the first thing TESNPC::Activate's greeting
	// asks (docs/re/AI.md 14.3 step 1), and with one set the engine asks nothing else: batch-1202-1033 leg 07, all 39 of Delphine's
	// conversations logged `the engine asked 3 topic(s): 00086496->00000000 ...` -- MQ106's exclusive branch 00083058 (start 00086496),
	// left on her from MQ106's conversation, while the server's opener was MQ201's blocking 00035D4A. The server decides the conversation,
	// so at our Activate the own branch is: kept when its starting topic is one of the server's lines; else the exclusive branch whose
	// starting topic the server opens on (a_serverExclusiveStart, 0 none); else none (the engine goes on to the blocking branch / Hello).
	// Arguments and result are starting topics (0: no branch).
	inline std::uint32_t OwnBranchStart(std::uint32_t a_currentStart, const std::set<std::uint32_t>& a_serverTopics, std::uint32_t a_serverExclusiveStart)
	{
		if (a_currentStart != 0 && a_serverTopics.contains(a_currentStart)) {
			return a_currentStart;
		}
		return a_serverExclusiveStart;
	}
}
