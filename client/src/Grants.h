#pragma once

#include "sk/net/Protocol.h"

#include <string>

namespace SKSE
{
	class SerializationInterface;
}

namespace shieldkin::grants
{
	// Story grants (docs/design/campaigns.md, slices 1-2; server-rs/src/grants.rs). Off unless
	// [Experimental] StoryGrants=1.
	//
	// What a story quest does to "the player" is a grant: every player of the campaign gets it, once, including a player who
	// wasn't there.
	//
	// CAPTURE (on the story authority: the world host, while this game runs its own quests; when the server runs them, its
	// runtime will emit grants itself). A grant is an effect on the player attributed to a story quest:
	//   - items and gold: TESContainerChangedEvent (an add from nowhere with no reference, or a removal to nowhere), then the
	//     inventory entry is checked: quest objects are never granted (one real copy; campaigns.md section 4).
	//   - shout words, shouts, dragon souls, spells, perks, faction ranks, map markers: a 2 Hz snapshot of the player's state
	//     diffed against the last (the engine has no event for them; the natives that change them are not hooked).
	//   Attribution (who gets the credit): a stage fragment that started in the last 8 s (the VM dispatch hook sees every
	//   QF_<quest>_<formid>.Fragment_N call: NoteFragment), else a TESQuestStageEvent in the last 4 s. The quest must be a
	//   story quest (not none, not miscellaneous/radiant; [Tune] grants.anyQuest=1 lifts that for fixtures). An effect with no
	//   such quest is the player's own (loot, a purchase, a level-up perk) and is never a grant.
	//
	// DELIVERY: each grant is applied through the same Papyrus natives the story used (AddItem, Game.TeachWord/UnlockWord,
	// Actor.AddShout/AddSpell/AddPerk/SetFactionRank, ModActorValue DragonSouls, AddToMap), then acknowledged. The grants
	// this game holds are kept in the co-save, with the inventory they went into, and reported on every load, so a save from
	// before a grant is given it again and a crash between applying and the ack gives nothing twice.
	// CATCH-UP: on joining, hello -> campaign -> loaded + ready -> the missing grants in ledger order -> recap -> caught-up;
	// then the reconcile check (what every non-fungible grant should have left is looked for and re-applied if missing),
	// logged, and reported to the server.
	// The recap is a list of HUD messages for now (the welcome screen is a later slice).

	void Install();   // event sinks (game thread, after data load)
	void Update();    // per frame (game thread)
	void OnGameLoaded();

	// Network thread: a ModEvent came in (anything not in shieldkin.grants is ignored).
	void OnModEvent(const sk::net::ModEvent& a_event);

	// The VM dispatch hook saw a script call: a stage fragment (QF_<quest>_<8 hex digits>) names the quest running it.
	void NoteFragment(const char* a_class);

	// The co-save (Coop.cpp owns the registration; these add and read the grants' record).
	void Revert();
	void Save(SKSE::SerializationInterface* a_intfc);
	void Load(SKSE::SerializationInterface* a_intfc, std::uint32_t a_type, std::uint32_t a_length);
	constexpr std::uint32_t kRecordType = 'GRNT';

	// Dev: "!grants" summary; "!grants words" (the words' form flags); "!grants held" (the grants this save holds).
	std::string Summary();
	void        Dev(const std::string& a_args);
}
