#pragma once
// (r1065, 12-26; docs/design/object-scripts.md section 12; the owner's rule of 19 Dec: no quest script runs in a player's game) Engine-free:
// whether this game's Papyrus VM drops an engine event it was about to send to a script of a quest the server runs, or to a script of one of
// that quest's aliases. Default-deny: everything is dropped but the rows of kOwnPlayers, which may only shrink. The server raises the same
// events on its own copy of the same scripts (sk-papyrus host.rs `send_all`) and its calls reach every game.
//
// One place for all of them: SkyrimVM's sinks send an event to the reference's own scripts and then relay it (0x140967780) to the scripts of the
// aliases that hold it and of its active effects, and both relays (0x1409675E0, 0x140967660) call the VM's SendEvent (VR +0x130) like the sinks do.
// So the vfunc Quests.cpp `SendEventHook` hooks hears an alias's event with the alias's own handle.
// Run by tools/test/test_assault_rules.py client/test/story_script_rules_test.cpp.
#include <cctype>
#include <cstdint>
#include <string_view>

namespace shieldkin::storyscripts
{
	// A VM handle as SkyrimScript::HandlePolicy makes it (GetHandleForObject 0x14093CFE0): the low 32 bits a form id; bits 32 to 47 0xFFFF for a form
	// itself, an alias's number (the form: its quest), or with bit 48 an inventory item's, with bit 49 an active effect's number (the form: who has it).
	enum class Kind
	{
		kForm,
		kAlias,
		kItem,
		kEffect,
	};
	struct Handle
	{
		Kind          kind{};
		std::uint32_t form{};
		std::int32_t  alias{ -1 };
	};
	constexpr Handle Read(std::uint64_t a_handle)
	{
		const auto form = static_cast<std::uint32_t>(a_handle & 0xFFFFFFFFull);
		const auto part = static_cast<std::uint32_t>((a_handle >> 32) & 0xFFFFull);
		const auto high = static_cast<std::uint32_t>(a_handle >> 48);
		if (high & 1u) {
			return { Kind::kItem, form, -1 };
		}
		if (high) {
			return { Kind::kEffect, form, -1 };
		}
		return part == 0xFFFFu ? Handle{ Kind::kForm, form, -1 } : Handle{ Kind::kAlias, form, static_cast<std::int32_t>(part) };
	}

	// What a game still runs of a server-run quest: a handler that acts on the one player whose game it is and on nothing shared, which the server
	// cannot run for that player. A row goes when the server does it (story_script_rules_test.cpp pins the count).
	struct Own
	{
		std::uint32_t    quest;  // server numbering
		std::int32_t     alias;  // -1: the quest's own scripts
		std::string_view event;  // lower case
		const char*      why;
	};
	inline constexpr Own kOwnPlayers[] = {
		{ 0x0003372B, 1, "onactivate", "MQ101FriendScript: a word to the player who presses a friend that takes no press; the server's VM has no IsActivationBlocked" },
		{ 0x0003372B, 12, "onactivate", "MQ101FriendScript: as alias 1" },
		{ 0x000FC1A2, -1, "onsleepstop", "PlayerSleepQuestScript: this player's own rest, its bonus and its message; the server hears no sleep" },
		{ 0x02008E3B, -1, "onsleepstop", "DLC1VampireSleepScript: this player's own rest as a vampire, its bonus and its message; the server hears no sleep" },
	};

	inline bool Same(std::string_view a_event, std::string_view a_lower)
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

	inline const Own* OwnPlayers(std::uint32_t a_quest, std::int32_t a_alias, std::string_view a_event)
	{
		for (const auto& o : kOwnPlayers) {
			if (o.quest == a_quest && o.alias == a_alias && Same(a_event, o.event)) {
				return &o;
			}
		}
		return nullptr;
	}

	struct Event
	{
		bool             gate{};         // [Experimental] StoryScriptsServer
		bool             serverRuns{};   // the server runs this game's story now (quests::ServerRuns)
		Handle           handle{};
		std::uint32_t    quest{};        // the handle's form, server numbering (0: not in the server's load order)
		bool             serverQuest{};  // the server told a stage of that quest: its stage ledger has it, or it set one
		std::string_view event{};
		bool             everyQuest{};   // (r1085) [Experimental] StoryScriptsEveryQuest
		bool             isQuest{};      // the handle's form is a quest (an alias's always is one)
		bool             mapped{ true };  // this game knows the server's load order (else `quest` is still this game's own number)
	};

	// The five masters every game loads first, at the same places: a quest of theirs is the server's before the load order is heard too. Any other
	// may be a mod's: SkyUI's and VRIK's quests hear OnPlayerLoadGame 9 ms before the first map (build 472, 14:40:03.776 and .785).
	inline constexpr std::uint32_t kFirstMasters = 5;

	// (r1085, 12-27) Whose script this is: the server's, for every quest of its load order, told a stage or not. The server's story runs a quest from
	// its start and has no word to say of one still at stage 0. Build 472, stall-mq103-claw-door: MS13 had no line, so each game's own
	// MS13GoldenClawScript heard OnContainerChanged of the copy the server handed it and set MS13 40, with the server at 0.
	inline bool ServersQuest(const Event& a_e)
	{
		const bool known = a_e.mapped || (a_e.handle.form >> 24) < kFirstMasters;
		return a_e.serverQuest || (a_e.everyQuest && known && (a_e.handle.kind == Kind::kAlias || (a_e.handle.kind == Kind::kForm && a_e.isQuest)));
	}

	inline bool Drop(const Event& a_e)
	{
		if (!a_e.gate || !a_e.serverRuns || !a_e.quest || !ServersQuest(a_e)) {
			return false;
		}
		// (a form that is no quest is never in the server's stage ledger; an effect's or an item's handle names the one who has it)
		if (a_e.handle.kind != Kind::kAlias && a_e.handle.kind != Kind::kForm) {
			return false;
		}
		return !OwnPlayers(a_e.quest, a_e.handle.alias, a_e.event);
	}
}
