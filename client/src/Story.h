#pragma once

#include <map>

#include "OwnMadeRules.h"
#include "sk/net/Protocol.h"

#include <string>
#include <vector>

namespace shieldkin::story
{
	// Shared story (docs/design/shared-story.md), slices 1-2:
	//  - The story authority (world host) reports every quest stage change to the server ledger.
	//  - Other clients compare the authority's stages with their own journal and log divergence
	//    (mirroring without running scripts is slice 3).
	//  - Story Guardian: actors the running quests depend on are protected while in a session
	//    (players can't kill them), and any that die anyway are logged and brought back.

	void Install();  // event sinks (game thread, after data load)
	void Update();   // per frame: registry refresh, queued resurrections

	//  - Divergence: every 1.5 s, the story's state in this game's world goes to the server (kWorldState), which
	//    compares it with the world host's: the references the story touched (kWorldWatch), the doors and
	//    activators near the player, the running quests' stages, the player's controls.

	// From the network (any thread).
	void OnAuthorityStage(const sk::net::QuestStage& a_stage);
	void OnWatch(const sk::net::WorldWatch& a_watch);
	// Every quest's stage per the authority (the server's ledger, sent on join and as it moves), server numbering.
	std::map<std::uint32_t, std::uint16_t> AuthorityStages();

	// Whether a running quest depends on this actor (filled into one of its aliases): a kill of it is a quest kill.
	bool IsQuestActor(RE::FormID a_id);

	// (r1012, OwnMadeRules.h; game thread) What of this game's story may need a run-time actor: the quests running here that have it in an
	// alias, a world encounter's apart, and whether a quest that still can makes actors of its base. `who` names the first quest found and why.
	// (r1030) overMade: only quests the server has over make it; overQuest is one of them (the server's id).
	struct Needs
	{
		bool        quest{};
		bool        encounter{};
		bool        makes{};
		bool        overMade{};
		std::uint32_t overQuest{};
		std::string who;
		std::string found;  // (r1124, OwnMadeFoundAlias) a quest's alias that has it and does not keep it, for the log
		std::vector<ownmade::Maker> makers;  // (r1043, OwnMadeExtra) every created alias that may have made it; empty: held by one, or none
	};
	Needs WhoNeeds(RE::Actor* a_actor);

	// (r1030, OwnMadeRules.h) `shieldkin.story over`: the quests the server has over. OnWelcome: a server took us in, and says it again.
	void OnModEvent(const sk::net::ModEvent& a_event);
	void OnWelcome(bool a_resumed);
	// (r1060, OwnMadeAwaitsWord; ServerWords) the link is gone, and the last server's word with it (net thread); whether none stands now; how many came.
	void          OnLinkLost();
	bool          AwaitsWord();
	std::uint32_t WordsHeard();
	// Whether the server has said it, and whether it has this quest (its id) over.
	bool OverHeard();
	bool OverThere(std::uint32_t a_serverQuest);

	// (any thread) the server refused this story NPC's death (statepipe.rs story_keeps): the Guardian puts it back up here.
	void Keep(RE::FormID a_id);

	// Dev: "!story [formid]" summary, or one actor's Guardian status.
	std::string Summary(RE::FormID a_query = 0);
}
