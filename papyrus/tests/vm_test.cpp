// Server-side Papyrus runtime: executes scripts assembled in Skyrim's .pex format (PexWriter) against a
// fake world, checking what real quest fragments rely on.
#undef NDEBUG
#include "PexWriter.h"
#include "sk/papyrus/Model.h"
#include "sk/papyrus/Vm.h"

#include <cassert>
#include <cstdio>
#include <filesystem>
#include <fstream>

using namespace sk::papyrus;
using namespace sk::papyrus::test;

namespace
{
	int g_failures = 0;
	void Check(bool a_ok, const char* a_what)
	{
		std::printf("  %s  %s\n", a_ok ? "ok  " : "FAIL", a_what);
		g_failures += a_ok ? 0 : 1;
	}

	Function NativeFn(const std::string& name, const std::string& ret, std::vector<std::pair<std::string, std::string>> params, bool global = false)
	{
		Function f;
		f.name = name, f.returnType = ret, f.params = std::move(params), f.isNative = true, f.isGlobal = global;
		return f;
	}

	Script Base(const std::string& name, const std::string& parent, std::vector<Function> fns)
	{
		Script s;
		s.name = name, s.parent = parent;
		for (auto& f : fns) s.states[""][Lower(f.name)] = f;
		return s;
	}

	constexpr std::uint32_t kQuest = 0x00039645, kLucan = 0x0001348A;

	// A small world in world_export.py's format: a hold with a town (exterior grid cell + the worldspace's
	// persistent cell), two NPCs (one templated), a voice-type list, a parent/child relationship, hostile factions.
	constexpr const char* kWorldTxt =
		"T 00000100 LCTN\nT 00000101 LCTN\nT 00000102 LCTN\nL 00000101 00000100\nL 00000102 00000000\nK 00000100 00000900\n"
		"K 00000102 00000900\nT 00000200 WRLD\nC 00000300 00000101 00000200 0\nC 00000301 00000000 00000200 0\nC 00000302 00000102 00000000 1\n"
		"T 00000400 REFR\nR 00000400 00000500 00000300 100 100 0 0 0 0 00000000:00000401\n"
		"T 00000401 REFR\nR 00000401 00000500 00000300 900 900 0 0 0 0 00000000:00000402\n"
		"T 00000402 REFR\nR 00000402 00000501 00000301 300 300 0 0 0 0\nRT 00000402 00000600\n"
		"T 00000403 REFR\nR 00000403 00000501 00000301 50000 50000 0 0 0 0\n"
		"T 00000410 ACHR\nR 00000410 00000700 00000300 10 10 0 0 0 0\nT 00000411 ACHR\nR 00000411 00000701 00000300 20 20 0 0 0 0\n"
		"T 00000412 ACHR\nR 00000412 00000703 00000302 0 0 0 0 0 0\n"
		"T 00000700 NPC_\nT 00000701 NPC_\nT 00000702 NPC_\nT 00000703 NPC_\n"
		"N 00000700 5 00000750 00000000 3 00000800 00000000 0\n"     // female, essential, child race, voice 800
		"N 00000701 5 00000000 00000000 2048 00000000 00000702 1\n"  // protected; traits from its template (702)
		"N 00000702 9 00000751 00000000 0 00000801 00000000 0\n"     // voice 801
		"N 00000703 9 00000751 00000000 0 00000000 00000000 0\n"     // no voice type
		"T 00000800 VTYP\nT 00000801 VTYP\nT 00000850 FLST\nF 00000850 00000800,00000802\nRC 00000750 4\nRC 00000751 0\n"
		"RL 00000700 00000701 4 00000950\nAT 00000950 1 ParentChild\nNF 00000700 00000960:0\nNF 00000701 00000961:0\n"
		"FR 00000960 00000961:1\nT 00000510 MISC\nV 00000510 25\n"
		"O 0 Test.esm\nT 00000A00 SPEL\nSP 00000700 00000A00\nT 00000B00 SCEN\nT 00000999 QUST\nSQ 00000B00 00000999\n"
		"T 00000960 FACT\nOW 00000400 00000960\n";

	// A Story Manager tree in quest_catalog.py's bindings format. Script events (SCPT): a branch per
	// keyword (GetEventData(GetIsID, K1, keyword)); its quest node tries QA (whose own condition wants
	// R1 to be NPC 701) then QB (aliases from R1 and L1). Location changes (CLOC): a quest node for
	// arriving in a hold (LocationHasKeyword on the event's L2) starts QD.
	constexpr const char* kStoryTxt =
		"Q 00005200 QA\nSE SCPT\nSC 72 0 0 0 1 00000701 00000000 7 0 12626\nE 0 SCPT R1\n"
		"Q 00005201 QB\nSE SCPT\nE 0 SCPT R1\nE 1 SCPT L1\n"
		"Q 00005202 QC\nSE SCPT\n"
		"Q 00005203 QD\nSE CLOC\nE 0 CLOC L2\n"
		"SM 00005000 E 00000000 00000000 0 SCPT 0 0\n"
		"SM 00005003 B 00005000 00005001 0 - 0 0\nSMC 00005003 576 0 0 0 1 314B0000 00005101 0 0 -1\n"  // listed before its previous sibling
		"SM 00005001 B 00005000 00000000 0 - 0 0\nSMC 00005001 576 0 0 0 1 314B0000 00005100 0 0 -1\n"
		"SM 00005002 Q 00005001 00000000 0 - 0 0\nSMQ 00005002 00005200 0\nSMQ 00005002 00005201 0\n"
		"SM 00005004 Q 00005003 00000000 0 - 0 0\nSMQ 00005004 00005202 0\n"
		"SM 00005010 E 00000000 00000000 0 CLOC 0 0\n"
		"SM 00005011 Q 00005010 00000000 0 - 0 0\nSMC 00005011 562 0 0 0 1 00000900 00000000 7 0 12876\nSMQ 00005011 00005203 0\n";

	// Runs one native through real bytecode: a probe script calls it (a method on `self`, or a global
	// when self is None) and hands the result to a capture native.
	class NativeProbe
	{
	public:
		explicit NativeProbe(Model& a_m) :
			_vm(a_m, [this](const std::string& n) -> std::optional<std::vector<std::uint8_t>> {
				auto it = _files.find(n);
				return it == _files.end() ? std::nullopt : std::optional(it->second);
			})
		{
			// The engine's classes, with the natives these checks call.
			auto natives = [](std::vector<std::tuple<const char*, const char*, bool>> a_fns) {
				std::vector<Function> out;
				for (auto& [name, ret, global] : a_fns) out.push_back(NativeFn(name, ret, {}, global));
				return out;
			};
			Add(Base("Form", "", natives({ { "GetGoldValue", "int", false }, { "RegisterForLOS", "none", false },
										   { "UnregisterForLOS", "none", false } })));
			Add(Base("ObjectReference", "Form", natives({ { "GetNthLinkedRef", "ObjectReference", false }, { "AddToMap", "none", false },
													  { "PlaceActorAtMe", "Actor", false }, { "GetEditorLocation", "Location", false },
													  { "IsMapMarkerVisible", "bool", false }, { "GetVoiceType", "VoiceType", false },
													  { "GetFactionOwner", "Faction", false } })));
			Add(Base("Actor", "ObjectReference", natives({ { "HasSpell", "bool", false }, { "AddSpell", "bool", false },
													   { "RemoveSpell", "bool", false }, { "HasFamilyRelationship", "bool", false },
													   { "HasParentRelationship", "bool", false }, { "IsHostileToActor", "bool", false },
													   { "IsBleedingOut", "bool", false }, { "GetActorBase", "ActorBase", false } })));
			Add(Base("ActorBase", "Form", natives({ { "GetSex", "int", false } })));
			Add(Base("Location", "Form", natives({ { "GetRefTypeAliveCount", "int", false } })));
			Add(Base("Scene", "Form", natives({ { "GetOwningQuest", "Quest", false } })));
			Add(Base("Keyword", "Form", natives({ { "SendStoryEvent", "none", false } })));
			Add(Base("Alias", "", {}));
			Add(Base("ReferenceAlias", "Alias", natives({ { "GetReference", "ObjectReference", false } })));
			Add(Base("Game", "", natives({ { "GetFormFromFile", "Form", true } })));
			Add(Base("Quest", "Form", {}));
			Add(Base("MiscObject", "Form", {}));
			a_m.BindNatives(_vm);
		}

		Value Run(const std::string& a_cls, const std::string& a_method, Value a_self, std::vector<Value> a_args = {})
		{
			const std::string name = "Probe" + std::to_string(_n++);
			Script            s;
			s.name = name;
			Function run;
			run.name = "Run", run.returnType = "None", run.params = { { "o", a_cls } }, run.locals = { { "r", "var" } };
			std::vector<Arg> call = a_self.IsNone() ? std::vector<Arg>{ Id(a_cls), Id(a_method), Id("r") } : std::vector<Arg>{ Id(a_method), Id("o"), Id("r") };
			for (std::size_t k = 0; k < a_args.size(); ++k) {
				run.params.push_back({ "a" + std::to_string(k), "var" });
				call.push_back(Id("a" + std::to_string(k)));
			}
			run.code = { Ins(a_self.IsNone() ? Op::kCallStatic : Op::kCallMethod, call), Ins(Op::kCallStatic, { Id(name), Id("Out"), Id("::nonevar"), Id("r") }) };
			s.states[""]["run"] = run;
			s.states[""]["out"] = NativeFn("Out", "none", { { "v", "var" } }, true);
			Add(s);
			Value out;
			_vm.Bind(name + ".Out", [&out](NativeCall& c) { out = c.args.empty() ? Value() : c.args[0]; return NativeResult{}; });
			a_args.insert(a_args.begin(), a_self);
			_vm.Call({ 0x777, -1 }, name, "Run", a_args);
			return out;
		}
		std::uint64_t Unbound() const { return _vm.stats.unbound; }
		sk::papyrus::Vm& Machine() { return _vm; }
		void          Add(const Script& a_s) { _files[Lower(a_s.name)] = _w.Write(a_s); }

	private:
		std::map<std::string, std::vector<std::uint8_t>> _files;
		PexWriter                                         _w;
		Vm                                                _vm;
		int                                               _n{ 0 };
	};

	void ModelChecks()
	{
		const auto path = std::filesystem::temp_directory_path() / "sk_papyrus_world_test.txt";
		std::ofstream(path) << kWorldTxt;
		Model m;
		Check(m.LoadWorld(path.string()), "model: loads a world export");
		std::filesystem::remove(path);
		constexpr std::uint32_t kQ = 0x00000999;
		m.bindings[kQ].forcedRefs[0] = 0x411;
		auto cond = [](std::uint16_t f, std::uint32_t p1 = 0, std::uint32_t p2 = 0, float v = 1.0f, std::uint8_t op = 0) {
			Condition c;
			c.func = f, c.p1 = p1, c.p2 = p2, c.value = v, c.op = op;
			return c;
		};
		auto is = [&](std::uint32_t subject, Condition c) { return m.Evaluate(kQ, { c }, subject); };
		Check(is(0x410, cond(426, 0x850)) && !is(0x411, cond(426, 0x850)) && is(0x411, cond(426, 0x801)),
			"conditions: GetIsVoiceType (a form list, and a voice type inherited from a template)");
		Check(!is(0x412, cond(426, 0x850)) && m.conditionsUnknown[426] == 0, "conditions: an NPC without a voice type has none of them");
		{
			const auto oldPath = std::filesystem::temp_directory_path() / "sk_papyrus_world_old.txt";
			std::ofstream(oldPath) << "T 00000410 ACHR\nR 00000410 00000700 00000300 10 10 0 0 0 0\nN 00000700 5 00000750 00000000 3\n";
			Model old;
			old.LoadWorld(oldPath.string());
			std::filesystem::remove(oldPath);
			Check(old.Evaluate(kQ, { cond(426, 0x850) }, 0x410) && old.conditionsUnknown[426] == 1,
				"conditions: an older export without voice types: unknown (passes, counted)");
		}
		Check(is(0x410, cond(70, 1)) && is(0x411, cond(70, 0)), "conditions: GetIsSex");
		Check(is(0x410, cond(365)) && !is(0x411, cond(365)), "conditions: IsChild (race flag, through the template)");
		Check(is(0x410, cond(259, 0x411)) && is(0x410, cond(261, 0x411)) && !is(0x411, cond(261, 0x410)) && is(0x411, cond(258, 0x410, 0x950)),
			"conditions: HasFamilyRelationship / HasParentRelationship (the parent's side only) / HasAssociationType");
		Check(is(0x410, cond(449, 0x411)) && is(0x411, cond(449, 0x410)) && is(0x410, cond(449, 0x412, 0, 0.0f)),
			"conditions: GetFactionRelation (enemies both ways; no relation is neutral)");
		Check(is(0x410, cond(354)) && is(0x411, cond(476)) && !is(0x411, cond(354)), "conditions: IsEssential, IsProtected from the plugin's flags");
		m.refs[0x700].essential = false;
		Check(!is(0x410, cond(354)), "conditions: a script's SetEssential(false) overrides the plugin");
		Check(is(0x101, cond(563, 0x600)) && !is(0x102, cond(563, 0x600)),
			"conditions: LocationHasRefType sees an exterior persistent reference (placed by the grid cell it stands in)");
		Check(is(0x410, cond(181, 0, 0x900)) && !is(0x412, cond(181, 0, 0x900)) && is(0x402, cond(180, 0x410, 0x900)),
			"conditions: HasSameEditorLocAsRef(Alias) compares the locations the keyword names (the same hold)");
		m.quests[kQ].running = true, m.quests[kQ].stage = 20, m.quests[kQ].done = { 10, 20 };
		Check(is(0, cond(56, kQ)) && is(0, cond(58, kQ, 0, 20.0f)) && is(0, cond(59, kQ, 10)) && !is(0, cond(59, kQ, 30)),
			"conditions: GetQuestRunning, GetStage, GetStageDone");

		NativeProbe probe(m);
		auto        actor = [](std::uint32_t f) { return Value::Obj({ f, -1 }, "actor"); };
		auto        ref = [](std::uint32_t f) { return Value::Obj({ f, -1 }, "objectreference"); };
		auto        form = [](std::uint32_t f, const char* t) { return Value::Obj({ f, -1 }, t); };
		Check(probe.Run("ActorBase", "GetSex", form(0x700, "actorbase")).AsInt() == 1 && probe.Run("ActorBase", "GetSex", form(0x701, "actorbase")).AsInt() == 0,
			"natives: ActorBase.GetSex (through the template's traits)");
		Check(probe.Run("ObjectReference", "GetNthLinkedRef", ref(0x400), { Value::Int(2) }).h.form == 0x402, "natives: GetNthLinkedRef follows the link chain");
		Check(probe.Run("Location", "GetRefTypeAliveCount", form(0x100, "location"), { form(0x600, "locationreftype") }).AsInt() == 1,
			"natives: Location.GetRefTypeAliveCount (a child location's persistent reference counts)");
		Check(probe.Run("Game", "GetFormFromFile", Value(), { Value::Int(0x400), Value::Str("test.esm") }).h.form == 0x400 &&
				  probe.Run("Game", "GetFormFromFile", Value(), { Value::Int(0x400), Value::Str("Other.esp") }).IsNone(),
			"natives: Game.GetFormFromFile (the export's load order)");
		const auto spell = form(0xA00, "spell");
		const bool before = probe.Run("Actor", "HasSpell", actor(0x411), { spell }).Truthy();
		probe.Run("Actor", "AddSpell", actor(0x411), { spell });
		probe.Run("Actor", "RemoveSpell", actor(0x410), { spell });
		Check(probe.Run("Actor", "HasSpell", actor(0x410), { spell }).Truthy() == false && !before && probe.Run("Actor", "HasSpell", actor(0x411), { spell }).Truthy() &&
				  m.events.back().rfind("cmd Actor.RemoveSpell", 0) == 0,
			"natives: HasSpell = the NPC's spells plus/minus AddSpell/RemoveSpell (still sent as commands)");
		Check(!probe.Run("ObjectReference", "IsMapMarkerVisible", ref(0x402)).Truthy(), "natives: a map marker starts undiscovered");
		probe.Run("ObjectReference", "AddToMap", ref(0x402));
		Check(probe.Run("ObjectReference", "IsMapMarkerVisible", ref(0x402)).Truthy(), "natives: AddToMap shows it");
		Check(probe.Run("Actor", "HasFamilyRelationship", actor(0x410), { Value() }).Truthy() && probe.Run("Actor", "HasParentRelationship", actor(0x410), { actor(0x411) }).Truthy() &&
				  !probe.Run("Actor", "HasParentRelationship", actor(0x411), { actor(0x410) }).Truthy(),
			"natives: HasFamilyRelationship / HasParentRelationship");
		Check(probe.Run("Actor", "IsHostileToActor", actor(0x410), { actor(0x411) }).Truthy() && !probe.Run("Actor", "IsHostileToActor", actor(0x410), { actor(0x412) }).Truthy(),
			"natives: IsHostileToActor (faction relations)");
		Check(probe.Run("ObjectReference", "GetVoiceType", actor(0x411)).h.form == 0x801 && probe.Run("Form", "GetGoldValue", form(0x510, "miscobject")).AsInt() == 25 &&
				  probe.Run("Scene", "GetOwningQuest", form(0xB00, "scene")).h.form == 0x999 && probe.Run("ObjectReference", "GetFactionOwner", ref(0x400)).h.form == 0x960,
			"natives: GetVoiceType, GetGoldValue, Scene.GetOwningQuest, GetFactionOwner from the export");
		probe.Run("Form", "RegisterForLOS", form(kQ, "quest"), { actor(0x410), ref(0x400) });
		const auto watching = m.losWatches.size();
		probe.Run("Form", "UnregisterForLOS", form(kQ, "quest"), { actor(0x410), ref(0x400) });
		Check(watching == 1 && m.losWatches.empty(), "natives: RegisterForLOS records the watch for the simulating game; UnregisterForLOS drops it");
		Check(!probe.Run("Actor", "IsBleedingOut", actor(0x410)).Truthy() && probe.Unbound() == 0, "natives: every native probed here is bound");
		const Value placed = probe.Run("ObjectReference", "PlaceActorAtMe", ref(0x400), { form(0x700, "actorbase") });
		Check(placed.type == "actor" && probe.Run("Actor", "GetActorBase", placed).h.form == 0x700 &&
				  probe.Run("ObjectReference", "GetEditorLocation", placed).h.form == 0x101,
			"model: a reference made at runtime knows its base object and stands where it was placed");
		Condition rt1, rt2;  // HasRefType 600 OR HasRefType 601 (a trailing OR, as the plugins often have)
		rt1.func = rt2.func = 561, rt1.value = rt2.value = 1.0f, rt1.p1 = 0x600, rt2.p1 = 0x601, rt1.orNext = rt2.orNext = true;
		m.bindings[kQ].conditions[3] = { rt1, rt2 };
		Check(probe.Run("ReferenceAlias", "GetReference", Value::Obj({ kQ, 3 }, "referencealias")).h.form == 0x402,
			"fills: find matching reference takes its candidates from an OR group of ref types");

		// Another quest's script, reached before that quest ever started: the game has run its OnInit.
		Script other;
		other.name = "OtherQuestScript", other.parent = "Quest", other.variables = { { "::Ready_var", "int", I(0) } };
		Function init;
		init.name = "OnInit", init.returnType = "None", init.code = { Ins(Op::kAssign, { Id("::Ready_var"), I(7) }) };
		Function ready;
		ready.name = "IsReady", ready.returnType = "int", ready.code = { Ins(Op::kReturn, { Id("::Ready_var") }) };
		other.states[""]["oninit"] = init, other.states[""]["isready"] = ready;
		probe.Add(other);
		m.bindings[0x998].scripts = { "OtherQuestScript" };
		Check(probe.Run("OtherQuestScript", "IsReady", form(0x998, "otherquestscript")).AsInt() == 7 && !m.quests[0x998].running,
			"model: a quest script first reached from elsewhere has had its OnInit (the quest itself isn't started)");

		// An array property from the plugin ("Actor[]"): its elements are actors, and each instance has its own copy.
		Script holder;
		holder.name = "ArrayHolder", holder.parent = "ObjectReference", holder.variables = { { "::Crew_var", "Actor[]", {} } };
		Property crew;
		crew.name = "Crew", crew.type = "Actor[]", crew.isAuto = true, crew.autoVar = "::Crew_var";
		holder.properties = { crew };
		Function first;  // Crew[0].IsBleedingOut(); Crew[0] = None
		first.name = "FirstBleeding", first.returnType = "bool", first.locals = { { "a", "Actor" }, { "r", "bool" } };
		first.code = { Ins(Op::kArrayGetElement, { Id("a"), Id("::Crew_var"), I(0) }), Ins(Op::kCallMethod, { Id("IsBleedingOut"), Id("a"), Id("r") }),
			Ins(Op::kArraySetElement, { Id("::Crew_var"), I(0), N() }), Ins(Op::kReturn, { Id("r") }) };
		holder.states[""]["firstbleeding"] = first;
		probe.Add(holder);
		Value arr;
		arr.t = Value::T::kArray, arr.arr = std::make_shared<std::vector<Value>>(std::vector<Value>{ Value::Obj({ 0x410, -1 }, "") });
		arr.arr->front().type.clear();  // as loaded from world.txt: untyped until the property's type applies
		m.world.scripts[0x401] = { "ArrayHolder" };
		m.world.props[0x401]["arrayholder"]["crew"] = arr;
		const Value bleeding = probe.Run("ArrayHolder", "FirstBleeding", ref(0x401));  // untyped, the call wouldn't resolve (None)
		Check(bleeding.t == Value::T::kBool && !bleeding.b && arr.arr->front().h.form == 0x410,
			"vm: array property elements take the declared type (Actor), and a script's writes don't touch the plugin's value");

		// ---- The Story Manager ----
		const auto storyPath = std::filesystem::temp_directory_path() / "sk_papyrus_story_test.txt";
		std::ofstream(storyPath) << kStoryTxt;
		Check(m.LoadBindings(storyPath.string()) && m.storyNodes.size() == 7 && m.bindings[0x5201].eventFills.size() == 2 &&
				  m.bindings[0x5200].startConditions.size() == 1 && m.bindings[0x5200].startConditions[0].p3 == 12626,
			"story: the bindings' Story Manager tree, quest events, start conditions and event aliases load");
		std::filesystem::remove(storyPath);
		StoryEvent scpt{ "SCPT", { { "K1", 0x5100 }, { "R1", 0x410 }, { "L1", 0x101 } }, {} };
		const auto started = m.SendStoryEvent(probe.Machine(), scpt);
		Check(started == std::vector<std::uint32_t>{ 0x5201 } && m.quests[0x5201].running && !m.quests[0x5200].running &&
				  m.quests[0x5201].fills[0] == 0x410 && m.quests[0x5201].fills[1] == 0x101,
			"story: a script event goes down its keyword's branch; QA's own condition refuses it, QB starts with R1/L1 as its aliases");
		Check(m.SendStoryEvent(probe.Machine(), scpt).empty(), "story: the same event again starts nothing (QB is running, QA still refuses)");
		Check(m.SendStoryEvent(probe.Machine(), { "SCPT", { { "K1", 0x5101 } }, {} }) == std::vector<std::uint32_t>{ 0x5202 },
			"story: another keyword takes the sibling branch (siblings ordered by their previous-sibling links)");
		Check(m.StartFromStory(probe.Machine(), 0x5203) && m.quests[0x5203].fills[0] == 0x100 && m.fillsByKind["story event"] == 3,
			"story: a cold start through the story event: the player arriving in the first location the tree accepts (a hold)");
		m.quests.erase(0x5201);
		Check(probe.Run("Keyword", "SendStoryEvent", form(0x5100, "keyword"), { form(0x102, "location"), actor(0x412) }).IsNone() &&
				  m.quests[0x5201].running && m.quests[0x5201].fills[0] == 0x412 && m.quests[0x5201].fills[1] == 0x102 && m.storyEventsSent.size() == 1,
			"story: Keyword.SendStoryEvent(akLoc, akRef1) from a script dispatches a script event (and is kept for cold starts)");
		Check(m.SendStoryEvent(probe.Machine(), { "SCPT", { { "K1", 0x5100 }, { "R1", 0x411 } }, {} }) == std::vector<std::uint32_t>{ 0x5200 } &&
				  m.quests[0x5200].fills[0] == 0x411,
			"story: with NPC 701 as R1 (a condition run on the event's data), QA takes the event");
		const auto standIn = probe.Run("ReferenceAlias", "GetReference", Value::Obj({ 0x5202, 5 }, "referencealias")).h.form;  // no fill rule
		const auto placeholdersBefore = m.placeholders;
		m.quests.erase(0x5201);
		m.SendStoryEvent(probe.Machine(), { "SCPT", { { "K1", 0x5100 }, { "R1", standIn }, { "L1", 0x101 } }, {} });
		Check(m.quests[0x5201].running && m.quests[0x5201].fills[0] == standIn && m.placeholders == placeholdersBefore + 1,
			"story: a sender's placeholder passed on through an event still counts as a placeholder fill");
		m.quests.erase(0x5201);
		m.storyEventsSent = { { "SCPT", { { "K1", 0x5100 }, { "R1", standIn }, { "L1", 0x101 } }, {} } };
		Check(!m.StartFromStory(probe.Machine(), 0x5201), "story: cold starts don't replay events carrying stand-ins");
	}

	struct FakeWorld : World
	{
		std::vector<std::string> ScriptsOn(const Handle& h) override
		{
			if (h.form == kQuest && h.alias < 0) return { "TestQuestScript" };
			return {};
		}
		std::optional<Value> PropertyValue(const Handle&, const std::string&, const std::string& p) override
		{
			if (Lower(p) == "alias_lucan") return Value::Obj({ kQuest, 0 }, "referencealias");
			if (Lower(p) == "reward") return Value::Int(250);
			return std::nullopt;
		}
	};
}

int main()
{
	std::map<std::string, std::vector<std::uint8_t>> files;
	PexWriter                                         w;
	auto add = [&](const Script& s) { files[Lower(s.name)] = w.Write(s); };

	add(Base("Form", "", {}));
	add(Base("Quest", "Form", { NativeFn("SetStage", "bool", { { "aiStage", "int" } }), NativeFn("GetStage", "int", {}),
								  NativeFn("SetObjectiveDisplayed", "none", { { "aiObjective", "int" }, { "abDisplayed", "bool" } }) }));
	add(Base("Alias", "", {}));
	add(Base("ReferenceAlias", "Alias", { NativeFn("GetReference", "ObjectReference", {}) }));
	add(Base("ObjectReference", "Form", { NativeFn("AddItem", "none", { { "akItem", "Form" }, { "aiCount", "int" } }) }));
	add(Base("Utility", "", { NativeFn("Wait", "none", { { "afSeconds", "float" } }, true) }));

	// scriptname TestQuestScript extends Quest
	Script q;
	q.name = "TestQuestScript", q.parent = "Quest";
	q.variables = { { "::Alias_Lucan_var", "ReferenceAlias", {} }, { "::Reward_var", "int", {} }, { "count", "int", I(0) },
		{ "::State", "string", S("") } };
	Property pa;
	pa.name = "Alias_Lucan", pa.type = "ReferenceAlias", pa.isAuto = true, pa.autoVar = "::Alias_Lucan_var";
	Property pr;
	pr.name = "Reward", pr.type = "int", pr.isAuto = true, pr.autoVar = "::Reward_var";
	q.properties = { pa, pr };
	Function frag;  // Fragment_10: show objective 10, count to 5 in a loop, pay Lucan, wait 2 s, set stage 20
	frag.name = "Fragment_10", frag.returnType = "None";
	frag.locals = { { "i", "int" }, { "more", "bool" }, { "ref", "ObjectReference" } };
	frag.code = {
		Ins(Op::kCallMethod, { Id("SetObjectiveDisplayed"), Id("self"), Id("::nonevar"), I(10), B(true) }),
		Ins(Op::kAssign, { Id("i"), I(0) }),
		Ins(Op::kCmpLt, { Id("more"), Id("i"), I(5) }),     // 2: loop head
		Ins(Op::kJmpF, { Id("more"), I(4) }),               // -> 7
		Ins(Op::kIAdd, { Id("count"), Id("count"), Id("i") }),
		Ins(Op::kIAdd, { Id("i"), Id("i"), I(1) }),
		Ins(Op::kJmp, { I(-4) }),                           // -> 2
		Ins(Op::kCallMethod, { Id("GetReference"), Id("::Alias_Lucan_var"), Id("ref") }),  // 7
		Ins(Op::kCallMethod, { Id("AddItem"), Id("ref"), Id("::nonevar"), N(), Id("::Reward_var") }),
		Ins(Op::kCallStatic, { Id("Utility"), Id("Wait"), Id("::nonevar"), F(2.0f) }),
		Ins(Op::kCallMethod, { Id("SetStage"), Id("self"), Id("::nonevar"), I(20) }),
		Ins(Op::kReturn, { N() }),
	};
	Function greet;  // state dispatch: Greet() returns 1 by default, 2 in state "busy"
	greet.name = "Greet", greet.returnType = "int";
	greet.code = { Ins(Op::kReturn, { I(1) }) };
	Function greetBusy = greet;
	greetBusy.code = { Ins(Op::kReturn, { I(2) }) };
	Function ask;  // Ask(): result = Greet() via callmethod on self
	ask.name = "Ask", ask.returnType = "int", ask.locals = { { "r", "int" } };
	ask.code = { Ins(Op::kCallMethod, { Id("Greet"), Id("self"), Id("r") }), Ins(Op::kReturn, { Id("r") }) };
	Function busy;
	busy.name = "BeBusy", busy.returnType = "None";
	busy.code = { Ins(Op::kAssign, { Id("::State"), S("busy") }) };
	Function parentCall;  // GetStage() override that adds 1000 to the native via callparent
	parentCall.name = "GetStage", parentCall.returnType = "int", parentCall.locals = { { "s", "int" } };
	parentCall.code = { Ins(Op::kCallParent, { Id("GetStage"), Id("s") }), Ins(Op::kIAdd, { Id("s"), Id("s"), I(1000) }), Ins(Op::kReturn, { Id("s") }) };
	Function noneCall;
	noneCall.name = "Broken", noneCall.returnType = "None", noneCall.locals = { { "nothing", "ObjectReference" } };
	noneCall.code = { Ins(Op::kCallMethod, { Id("AddItem"), Id("nothing"), Id("::nonevar"), N(), I(1) }) };
	for (auto* f : { &frag, &greet, &ask, &busy, &parentCall, &noneCall }) q.states[""][Lower(f->name)] = *f;
	q.states["busy"]["greet"] = greetBusy;
	add(q);

	// Round trip: what the writer emits, the loader reads.
	std::string err;
	auto        loaded = Load(files["testquestscript"], &err);
	Check(loaded && loaded->states[""].size() == 6 && loaded->states["busy"].size() == 1 && loaded->properties.size() == 2,
		"pex: assembled script loads back (functions, states, properties)");

	FakeWorld world;
	Vm        vm(world, [&](const std::string& n) -> std::optional<std::vector<std::uint8_t>> {
        auto it = files.find(n);
        return it == files.end() ? std::nullopt : std::optional(it->second);
    });
	std::vector<std::string> trace;
	int                      stage = 10;
	vm.Bind("Quest.SetObjectiveDisplayed", [&](NativeCall& c) {
		trace.push_back("objective " + std::to_string(c.args[0].AsInt()) + (c.args[1].Truthy() ? " shown" : " hidden"));
		return NativeResult{};
	});
	vm.Bind("Quest.SetStage", [&](NativeCall& c) {
		stage = c.args[0].AsInt();
		trace.push_back("stage " + std::to_string(stage));
		return NativeResult{ Value::Bool(true) };
	});
	vm.Bind("Quest.GetStage", [&](NativeCall&) { return NativeResult{ Value::Int(stage) }; });
	vm.Bind("ReferenceAlias.GetReference", [&](NativeCall& c) {
		trace.push_back("alias " + std::to_string(c.self.h.alias) + " of " + std::to_string(c.self.h.form));
		return NativeResult{ Value::Obj({ kLucan, -1 }, "objectreference") };
	});
	vm.Bind("ObjectReference.AddItem", [&](NativeCall& c) {
		trace.push_back("additem to " + std::to_string(c.self.h.form) + " x" + std::to_string(c.args[1].AsInt()));
		return NativeResult{};
	});
	vm.Bind("Utility.Wait", [&](NativeCall& c) { return NativeResult{ {}, c.args[0].AsFloat() }; });

	const Handle quest{ kQuest, -1 };
	Check(vm.Call(quest, "TestQuestScript", "Fragment_10"), "vm: starts a stage fragment on the quest's attached script");
	Check(trace.size() == 3 && trace[0] == "objective 10 shown" && trace[1] == "alias 0 of " + std::to_string(kQuest) &&
			  trace[2] == "additem to " + std::to_string(kLucan) + " x250",
		"vm: natives run in order, with plugin-bound properties (alias, reward)");
	Check(!vm.Idle() && stage == 10, "vm: Utility.Wait suspends the fragment (latent native)");
	vm.Tick(1.0);
	Check(stage == 10, "vm: still waiting after 1 s");
	vm.Tick(2.5);
	Check(stage == 20 && vm.Idle(), "vm: resumes after the wait and finishes (SetStage 20)");

	// State dispatch and callparent, via direct calls whose results land in the quest's variables.
	Script caller;
	caller.name = "Caller", caller.parent = "";
	Function run;
	run.name = "Run", run.returnType = "None", run.params = { { "q", "TestQuestScript" } }, run.locals = { { "a", "int" }, { "b", "int" }, { "c", "int" } };
	run.code = {
		Ins(Op::kCallMethod, { Id("Ask"), Id("q"), Id("a") }),
		Ins(Op::kCallMethod, { Id("BeBusy"), Id("q"), Id("::nonevar") }),
		Ins(Op::kCallMethod, { Id("Ask"), Id("q"), Id("b") }),
		Ins(Op::kCallMethod, { Id("GetStage"), Id("q"), Id("c") }),
		Ins(Op::kCallStatic, { Id("Caller"), Id("Report"), Id("::nonevar"), Id("a"), Id("b"), Id("c") }),
	};
	caller.states[""]["run"] = run;
	caller.states[""]["report"] = NativeFn("Report", "none", { { "a", "int" }, { "b", "int" }, { "c", "int" } }, true);
	files["caller"] = w.Write(caller);
	int a = -1, b = -1, c = -1;
	vm.Bind("Caller.Report", [&](NativeCall& call) {
		a = call.args[0].AsInt(), b = call.args[1].AsInt(), c = call.args[2].AsInt();
		return NativeResult{};
	});
	vm.Call({ 0x777, -1 }, "Caller", "Run", { Value::Obj(quest, "testquestscript") });
	Check(a == 1 && b == 2, "vm: state dispatch (Greet() returns 2 once the instance is in state \"busy\")");
	Check(c == 1020, "vm: script override + callparent reaches the native (GetStage 20 + 1000)");

	const auto errs = vm.stats.errors;
	vm.Call(quest, "TestQuestScript", "Broken");
	Check(vm.stats.errors == errs + 1 && vm.errors.back().find("None object (nothing; self 00039645)") != std::string::npos,
		"vm: calling a method on None logs an error (naming what was None) and continues (Papyrus semantics)");

	vm.Call(quest, "TestQuestScript", "Fragment_10");
	Check(vm.stats.unbound == 0, "vm: every native used here is bound (unbound natives are counted for coverage)");

	ModelChecks();

	std::printf("%s\n", g_failures ? "papyrus vm: FAILURES" : "papyrus vm: all checks passed");
	return g_failures ? 1 : 0;
}
