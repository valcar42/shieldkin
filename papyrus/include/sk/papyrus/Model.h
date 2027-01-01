#pragma once
// The server's world model as Papyrus sees it (docs/design/world-model.md): quest state, alias fills,
// references, items, factions and globals, plus the natives that act on them. Natives that need an
// engine (combat, scenes, animation, movement) become *commands* for the game simulating that actor.
// Everything that happens is appended to `events` (the cold-run timeline and the test oracle).

#include "sk/papyrus/Vm.h"

#include <cstdint>
#include <functional>
#include <map>
#include <optional>
#include <set>
#include <string>
#include <vector>

namespace sk::papyrus
{
	constexpr std::uint32_t kPlayerRef = 0x00000014;
	constexpr std::uint32_t kPlayerBase = 0x00000007;

	struct QuestState
	{
		bool                                running{ false }, completed{ false };
		bool                                initialized{ false };  // its scripts have had OnInit
		std::int32_t                        stage{ 0 };
		std::set<std::int32_t>              done;
		std::map<std::int32_t, std::string> objectives;  // index -> "displayed" | "completed" | "failed"
		std::map<std::int32_t, std::uint32_t> fills;     // alias id -> reference
		std::set<std::int32_t>              unfillable;  // aliases a fill without stand-ins found nothing for
	};

	struct RefState
	{
		bool                                   enabled{ true }, dead{ false }, locked{ false };
		std::map<std::uint32_t, std::int32_t>  items;    // base form -> count
		std::map<std::uint32_t, std::int32_t>  factions; // faction -> rank
		std::map<std::string, float>           av;       // actor values (lower-case name) as changed by scripts
		std::map<std::uint32_t, std::int32_t>  relationships;
		std::optional<bool>                    essential, protectedFlag, invulnerable;  // as set by scripts; unset: the plugin's flags
		bool                                   cleared{ false };  // locations
		std::set<std::uint32_t>                spellsAdded, spellsRemoved;  // AddSpell/AddShout, RemoveSpell/RemoveShout
		bool                                   onMap{ false }, fastTravel{ false };  // map markers (AddToMap)
		std::optional<std::uint32_t>           owner;    // SetFactionOwner/SetActorOwner (0: nobody)
	};

	// RegisterForLOS & co: the game simulating the viewer reports line-of-sight changes (OnGainLOS/OnLostLOS).
	struct LosWatch
	{
		Handle        h;
		std::string   script;
		std::uint32_t viewer{ 0 }, target{ 0 };
		bool          gain{ true }, lost{ true }, single{ false };
	};

	// RegisterForUpdate & co: OnUpdate / OnUpdateGameTime delivered to one script instance.
	struct Timer
	{
		Handle      h;
		std::string script, event;
		double      due{ 0.0 }, interval{ 0.0 };  // interval 0 = single
	};

	struct Fragment
	{
		std::int32_t stage;
		std::string  script, function;
	};

	// One plugin condition (CTDA): `func(params) <op> value`, OR-chained to the next one if `orNext`.
	struct Condition
	{
		std::uint16_t func{ 0 };
		std::uint8_t  op{ 0 };  // 0 ==, 1 !=, 2 >, 3 >=, 4 <, 5 <=
		bool          orNext{ false }, useAliases{ false };
		float         value{ 0.0f };
		std::uint32_t global{ 0 };  // compare against this global's value instead
		std::uint32_t p1{ 0 }, p2{ 0 }, runOn{ 0 }, ref{ 0 };  // run on: 0 subject, 2 a reference, 7 story event data, ...
		std::int32_t  p3{ -1 };                                // run on event data: the member ("R1" as a 2-char code)
	};

	// A Story Manager event: its type ("SCPT" from Keyword.SendStoryEvent, "CLOC" when someone changes
	// location, "KILL"...) and its data by member: L1/L2 locations, R1/R2 references, K1 the keyword,
	// V1/V2 values (the names quest aliases and conditions use to pick them).
	struct StoryEvent
	{
		std::string                          type;
		std::map<std::string, std::uint32_t> forms;
		std::map<std::string, float>         values;
	};

	// The Story Manager tree (SMEN/SMBN/SMQN): an event node per event type, branch nodes, quest nodes.
	struct StoryNode
	{
		char          kind{ 'B' };  // 'E' event, 'B' branch, 'Q' quest node
		std::uint32_t parent{ 0 }, previous{ 0 }, flags{ 0 }, maxConcurrent{ 0 }, numQuests{ 0 };  // quest nodes: quest flags << 16
		std::string   event;
		std::vector<Condition>                               conditions;
		std::vector<std::pair<std::uint32_t, std::uint32_t>> quests;  // quest nodes: (quest, flags), tried in order
	};

	struct QuestBinding
	{
		std::string                                   editorId;
		std::vector<std::string>                      scripts;
		std::map<std::string, std::map<std::string, Value>> props;  // script (lower) -> prop (lower) -> value
		std::vector<Fragment>                         fragments;
		std::map<std::int32_t, std::vector<std::string>> aliasScripts;
		std::map<std::int32_t, std::map<std::string, std::map<std::string, Value>>> aliasProps;
		std::map<std::int32_t, std::uint32_t>         forcedRefs;   // alias -> reference (plugin ALFR)
		std::map<std::int32_t, std::uint32_t>         uniqueActors; // alias -> NPC base whose one placed actor fills it (ALUA)
		std::map<std::int32_t, std::pair<std::uint32_t, std::int32_t>> externals;  // alias -> (quest, alias) (ALEQ/ALEA)
		std::map<std::int32_t, std::uint32_t>         creates;      // alias -> base object to create (ALCO)
		std::map<std::int32_t, std::int32_t>          createAt;     // created alias -> the alias it's placed at (ALCA)
		std::map<std::int32_t, std::vector<Condition>> conditions;  // alias -> fill conditions (find matching reference)
		std::map<std::int32_t, std::uint32_t>         forcedLocations;  // location alias -> location (ALFL)
		std::map<std::int32_t, std::pair<std::int32_t, std::uint32_t>> fromAlias;  // location alias -> (ref alias, keyword) (ALFA/KNAM)
		std::map<std::int32_t, std::pair<std::int32_t, std::uint32_t>> locationRefs;  // ref alias -> (location alias, ref type) (ALRT)
		std::set<std::int32_t>                        locationAliases;
		std::string                                   startEvent;       // the story event that starts it (ENAM)
		std::vector<Condition>                        startConditions;  // its Story Manager conditions
		std::map<std::int32_t, std::string>           eventFills;       // alias -> story event member (ALFE/ALFD)
	};

	// Static world data exported from the plugins (tools/re/world_export.py).
	struct WorldData
	{
		struct Ref
		{
			std::uint32_t                                         base{ 0 }, cell{ 0 };
			float                                                 pos[3]{}, rot[3]{};
			std::vector<std::pair<std::uint32_t, std::uint32_t>>  links;  // (keyword or 0, linked ref)
		};
		struct Cell
		{
			std::uint32_t location{ 0 }, world{ 0 };
			bool          interior{ false };
			std::optional<std::pair<std::int32_t, std::int32_t>> grid;  // exterior grid (XCLC; newer exports)
			bool          persistent{ false };                         // a worldspace's persistent cell (newer exports)
		};
		struct Npc
		{
			std::int32_t  level{ 1 };
			std::uint32_t race{ 0 }, crimeFaction{ 0 }, flags{ 0 };  // ACBS flags: 0x1 female, 0x2 essential, 0x20 unique, 0x800 protected
			std::uint32_t voice{ 0 }, tmpl{ 0 }, tmplFlags{ 0 };     // template flags: 0x1 traits (race, sex, voice) from the template
		};
		struct Relationship
		{
			std::uint32_t a{ 0 }, b{ 0 }, association{ 0 };  // NPC bases; for parent/child associations `a` is the parent
			std::int32_t  rank{ 0 };                         // 4 lover .. 0 acquaintance .. -4 archnemesis
		};
		std::map<std::uint32_t, std::string>                types;  // record type ("NPC_", "ACHR", ...)
		std::map<std::uint32_t, Ref>                        refs;
		std::map<std::uint32_t, Cell>                       cells;
		std::map<std::uint32_t, std::vector<std::uint32_t>> keywords, lists;
		std::map<std::uint32_t, Npc>                        npcs;
		std::map<std::uint32_t, float>                      globals;
		std::map<std::uint32_t, std::uint32_t>              parentLocation;
		std::map<std::uint32_t, std::vector<std::uint32_t>> refTypes;     // ref -> location ref types (XLRT)
		std::map<std::uint32_t, std::vector<std::pair<std::uint32_t, std::int32_t>>> npcFactions;  // NPC base -> (faction, rank)
		std::map<std::uint32_t, std::uint32_t>                raceFlags;          // RACE DATA flags: 0x4 child
		std::vector<Relationship>                             relationships;      // RELA
		std::map<std::uint32_t, std::pair<std::uint32_t, std::string>> associations;  // ASTP -> (flags: 0x1 family, editor id)
		std::map<std::uint32_t, std::vector<std::pair<std::uint32_t, std::int32_t>>> factionRelations;  // faction -> (other, 0 neutral 1 enemy 2 ally 3 friend)
		std::map<std::uint32_t, std::int32_t>                 values;             // item base gold value
		std::map<std::uint32_t, std::vector<std::uint32_t>>   spells;             // NPC base -> spells and shouts (SPLO)
		std::map<std::uint32_t, std::uint32_t>                sceneQuests;        // scene -> its quest
		std::map<std::uint32_t, std::uint32_t>                owners;             // reference or cell -> owner (NPC or faction)
		std::vector<std::string>                              loadOrder;          // plugin names; a form id's high byte indexes this
		// Scripts attached to references and base objects, with property values (VMAD).
		std::map<std::uint32_t, std::vector<std::string>>                         scripts;
		std::map<std::uint32_t, std::map<std::string, std::map<std::string, Value>>> props;  // form -> script -> prop
	};

	class Model : public World
	{
	public:
		// Loads tools/re/quest_catalog.py --bindings output.
		bool LoadBindings(const std::string& a_path, std::string* a_error = nullptr);
		// Loads tools/re/world_export.py output (and seeds globals with their starting values).
		bool LoadWorld(const std::string& a_path, std::string* a_error = nullptr);
		// The Papyrus class for a form's record type ("ACHR" -> "Actor"), "" if unknown.
		std::string ClassOf(std::uint32_t a_form) const;
		bool        IsA(const Handle& a_h, const std::string& a_type) override;

		WorldData world;

		std::vector<std::string> ScriptsOn(const Handle& a_h) override;
		std::optional<Value>     PropertyValue(const Handle& a_h, const std::string& a_script, const std::string& a_prop) override;
		void                     InstanceCreated(const Handle& a_h, const std::string& a_script) override;

		// Binds the natives this model implements.
		void BindNatives(Vm& a_vm);

		// Quest flow: Start runs OnInit and fills forced aliases; SetStage records the stage and runs
		// its fragments (the authoritative transition, validated by the caller against the catalogue).
		bool Start(Vm& a_vm, std::uint32_t a_quest);
		bool SetStage(Vm& a_vm, std::uint32_t a_quest, std::int32_t a_stage);

		// Advances script timers (RegisterForUpdate...) to a_now.
		void Tick(Vm& a_vm, double a_now);
		bool HasTimers() const { return !timers.empty(); }

		std::map<std::uint32_t, QuestBinding> bindings;
		std::map<std::uint32_t, QuestState>   quests;
		std::map<std::uint32_t, RefState>     refs;
		std::map<std::uint32_t, float>        globals;
		std::vector<Timer>                    timers;
		std::vector<LosWatch>                 losWatches;
		std::vector<std::string>              events;  // timeline: "stage MS13 10", "cmd StartCombat ..." ...
		// Aliases nobody filled get a stand-in reference so scripts keep running (cold runs, coverage);
		// the alias-fill engine replaces this.
		bool                                  placeholderFills{ true };
		bool                                  runFragments{ true };  // false: SetStage records only (per-fragment coverage runs)
		std::uint64_t                         placeholders{ 0 };
		std::vector<std::pair<std::uint32_t, std::int32_t>> placeholderAliases;  // (quest, alias) of each placeholder fill
		std::map<std::string, std::uint64_t>  fillsByKind;  // how aliases got filled (forced, unique, ...)
		std::map<std::uint16_t, std::uint64_t> conditionsUnknown;
		std::uint64_t                          fillNoCandidates{ 0 }, fillNoneMatched{ 0 };
		std::map<std::uint16_t, std::uint64_t> failedBy;  // first failing condition function when candidates existed  // condition functions not implemented yet (evaluated as true)

		// Evaluates plugin conditions with `a_subject` as the subject (OR binds tighter than AND).
		bool Evaluate(std::uint32_t a_quest, const std::vector<Condition>& a_conds, std::uint32_t a_subject);

		// ---- The Story Manager (bindings: SM/SMC/SMQ, quest SE/SC/E lines) ----
		std::map<std::uint32_t, StoryNode> storyNodes;
		std::vector<StoryEvent>            storyEventsSent;  // what scripts have sent (cold starts replay them)
		std::uint64_t                      storyStarts{ 0 };
		// Dispatches a story event the way the game does: event node, then branch and quest nodes in order,
		// each behind its conditions; a quest starts if it isn't running, its own conditions pass and its
		// event aliases can be filled from the event. Returns the quests it started.
		std::vector<std::uint32_t> SendStoryEvent(Vm& a_vm, const StoryEvent& a_event);
		// Starts a quest through its story event, as the game would: an event of its type that scripts
		// sent, or for location changes (CLOC) the player entering the first location the conditions
		// accept. False if no event reaches it (the caller can still start it cold).
		bool StartFromStory(Vm& a_vm, std::uint32_t a_quest);

	private:
		std::uint32_t Fill(std::uint32_t a_quest, std::int32_t a_alias);
		std::string   Name(std::uint32_t a_quest);
		void          Event(std::string a_e) { events.push_back(std::move(a_e)); }
		std::map<std::uint32_t, std::uint32_t> _placedByBase;
		std::multimap<std::uint32_t, std::uint32_t> _refsByBase, _refsByRefType;
		std::map<std::uint32_t, std::vector<std::uint32_t>> _npcsByFaction;
		std::vector<std::uint32_t>             _actors, _locations;
		std::optional<float>  ConditionValue(std::uint32_t a_quest, const Condition& a_c, std::uint32_t a_subject);
		std::pair<bool, bool> TryStoryNode(Vm* a_vm, std::uint32_t a_node, const StoryEvent& a_event, std::uint32_t a_only,
			std::vector<std::uint32_t>& a_started);  // (started a quest, consumed the event); no vm: a dry run
		bool                  StartWithEvent(Vm* a_vm, std::uint32_t a_quest, const StoryEvent& a_event);
		std::map<std::uint32_t, std::vector<std::uint32_t>> _storyChildren;  // node -> children in sibling order (0: event nodes)
		const StoryEvent*     _event{ nullptr };  // the story event being dispatched (conditions on its data)
		std::set<std::uint32_t> _placeholderRefs;  // stand-ins handed out by Fill
		// References made at runtime (created aliases, PlaceAtMe): base object, and where they were placed:
		// a reference, or (for created aliases) the alias of their quest they're created at, filled when asked.
		struct Created
		{
			std::uint32_t base{ 0 }, at{ 0 }, quest{ 0 };
			std::int32_t  atAlias{ -1 };
		};
		std::map<std::uint32_t, Created> _created;
		std::uint32_t PlacedAt(std::uint32_t a_ref);  // the placed reference a runtime one stands at (itself otherwise)
		std::uint32_t         FindMatching(std::uint32_t a_quest, std::int32_t a_alias, const std::vector<Condition>& a_conds);
		std::uint32_t         EditorLocation(std::uint32_t a_ref);
		void                  LocatePersistentRefs();
		bool                  InLocation(std::uint32_t a_loc, std::uint32_t a_within) const;
		std::uint32_t         LocationWithKeyword(std::uint32_t a_loc, std::uint32_t a_keyword) const;  // a_loc or its nearest parent with it
		// Actors: a reference's base object (the player's is the Player NPC), and the record its traits
		// (race, sex, voice) come from once templates are followed.
		std::uint32_t          BaseOf(std::uint32_t a_ref) const;
		const WorldData::Npc*  Traits(std::uint32_t a_base) const;
		bool                   ActorFlag(std::uint32_t a_ref, std::uint32_t a_acbs, std::optional<bool> RefState::* a_set);
		std::set<std::uint32_t> FactionsOf(std::uint32_t a_ref);
		std::optional<std::int32_t> FactionReaction(std::uint32_t a_ref, std::uint32_t a_other);  // nullopt: no faction data
		const WorldData::Relationship* FindRelationship(std::uint32_t a_ref, std::uint32_t a_other, bool a_ordered,
			const std::function<bool(const WorldData::Relationship&)>& a_match) const;
		std::int32_t           RelationshipRank(std::uint32_t a_ref, std::uint32_t a_other);
		std::set<std::pair<std::uint32_t, std::uint32_t>> _refTypesInLocation;  // (location, location ref type)
		std::map<std::uint32_t, std::uint32_t>    _persistentLocation;         // exterior persistent ref -> location of the cell it stands in
		std::multimap<std::uint32_t, std::size_t> _relationshipsOf;            // NPC base -> index into world.relationships
		bool                                      _voices{ false };             // the export has NPC voice types
		std::set<std::uint32_t>                _wordsUnlocked;  // NPC base -> its placed actor (unique actors)
		std::map<std::pair<std::uint32_t, std::uint32_t>, std::int32_t> _keywordData;  // (location, keyword) -> value
		std::uint32_t _nextRef{ 0xFD000000 };
		Vm*           _vm{ nullptr };
	};
}
