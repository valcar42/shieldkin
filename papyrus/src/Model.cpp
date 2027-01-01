#include "sk/papyrus/Model.h"

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <fstream>
#include <random>
#include <sstream>

namespace sk::papyrus
{
	namespace
	{
		std::string Hex(std::uint32_t a_v)
		{
			char b[16];
			std::snprintf(b, sizeof b, "%08X", a_v);
			return b;
		}

		std::string Unescape(const std::string& a_s)
		{
			std::string out;
			for (std::size_t i = 0; i < a_s.size(); ++i) {
				if (a_s[i] == '%' && i + 2 < a_s.size()) {
					out += static_cast<char>(std::stoi(a_s.substr(i + 1, 2), nullptr, 16));
					i += 2;
				} else {
					out += a_s[i];
				}
			}
			return out;
		}

		Value ObjValue(std::uint32_t a_form, std::int32_t a_alias)
		{
			if (!a_form) {
				return Value::None();
			}
			Value v;
			v.t = Value::T::kObject;
			v.h = { a_form, a_alias >= 0 ? a_alias : -1 };
			return v;  // type filled from the property's declared type by the VM
		}

		// "obj F A" | "objs F:A F:A" | "int n" | "float x" | "bool b" | "str s"
		std::optional<Value> ParseValue(std::istringstream& a_in)
		{
			std::string kind;
			a_in >> kind;
			if (kind == "obj") {
				std::string f;
				std::int32_t a = -1;
				a_in >> f >> a;
				return ObjValue(static_cast<std::uint32_t>(std::stoul(f, nullptr, 16)), a);
			}
			if (kind == "objs") {
				Value arr;
				arr.t = Value::T::kArray;
				arr.arr = std::make_shared<std::vector<Value>>();
				for (std::string tok; a_in >> tok;) {
					const auto c = tok.find(':');
					arr.arr->push_back(ObjValue(static_cast<std::uint32_t>(std::stoul(tok.substr(0, c), nullptr, 16)), std::stoi(tok.substr(c + 1))));
				}
				return arr;
			}
			std::string v;
			std::getline(a_in >> std::ws, v);
			if (kind == "int") return Value::Int(std::stoi(v));
			if (kind == "float") return Value::Float(std::stof(v));
			if (kind == "bool") return Value::Bool(v == "1");
			if (kind == "str") return Value::Str(Unescape(v));
			return std::nullopt;
		}

		std::uint32_t Self(const NativeCall& c) { return c.self.h.form; }
		std::int32_t  ArgI(const NativeCall& c, std::size_t k, std::int32_t d = 0) { return k < c.args.size() ? c.args[k].AsInt() : d; }
		float         ArgF(const NativeCall& c, std::size_t k, float d = 0.0f) { return k < c.args.size() ? c.args[k].AsFloat() : d; }
		bool          ArgB(const NativeCall& c, std::size_t k, bool d) { return k < c.args.size() ? c.args[k].Truthy() : d; }
		std::uint32_t ArgRef(const NativeCall& c, std::size_t k) { return k < c.args.size() && c.args[k].t == Value::T::kObject ? c.args[k].h.form : 0; }

		// "func op or aliases value p1 p2 runOn ref [p3]" (quest_catalog.py ctda_fields)
		Condition ParseCondition(std::istringstream& a_in)
		{
			Condition   c;
			int         op = 0, orNext = 0, aliases = 0;
			std::string value, p1, p2, ref;
			a_in >> c.func >> op >> orNext >> aliases >> value >> p1 >> p2 >> c.runOn >> ref;
			if (std::int32_t p3; a_in >> p3) c.p3 = p3;  // older bindings: no p3
			c.op = static_cast<std::uint8_t>(op), c.orNext = orNext != 0, c.useAliases = aliases != 0;
			if (value.rfind("G:", 0) == 0) c.global = static_cast<std::uint32_t>(std::stoul(value.substr(2), nullptr, 16));
			else c.value = std::stof(value);
			c.p1 = static_cast<std::uint32_t>(std::stoul(p1, nullptr, 16));
			c.p2 = static_cast<std::uint32_t>(std::stoul(p2, nullptr, 16));
			c.ref = static_cast<std::uint32_t>(std::stoul(ref, nullptr, 16));
			return c;
		}

		// A story event member as conditions encode it: two characters in the low 16 bits ("R1" = 0x3152).
		std::string Member(std::uint32_t a_code)
		{
			std::string m;
			for (int k = 0; k < 4; ++k) {
				const char ch = static_cast<char>((a_code >> (8 * k)) & 0xFF);
				if (ch) m += ch;
			}
			return m;
		}
	}

	bool Model::LoadBindings(const std::string& a_path, std::string* a_error)
	{
		std::ifstream in(a_path);
		if (!in) {
			if (a_error) *a_error = "cannot open " + a_path;
			return false;
		}
		QuestBinding* q = nullptr;
		auto          hex = [](const std::string& a_s) { return static_cast<std::uint32_t>(std::stoul(a_s, nullptr, 16)); };
		for (std::string line; std::getline(in, line);) {
			std::istringstream ls(line);
			std::string        tag;
			ls >> tag;
			if (tag == "SM") {  // the Story Manager tree (after the quests)
				std::string node, kind, parent, previous, event;
				StoryNode   n;
				ls >> node >> kind >> parent >> previous >> n.flags >> event >> n.maxConcurrent >> n.numQuests;
				n.kind = kind.empty() ? 'B' : kind[0], n.parent = hex(parent), n.previous = hex(previous), n.event = event == "-" ? "" : event;
				storyNodes[hex(node)] = n;
				continue;
			}
			if (tag == "SMC" || tag == "SMQ") {
				std::string node;
				ls >> node;
				auto& n = storyNodes[hex(node)];
				if (tag == "SMC") {
					n.conditions.push_back(ParseCondition(ls));
				} else {
					std::string   quest;
					std::uint32_t flags = 0;
					ls >> quest >> flags;
					n.quests.emplace_back(hex(quest), flags);
				}
				continue;
			}
			if (tag == "Q") {
				std::string form, edid;
				ls >> form >> edid;
				q = &bindings[static_cast<std::uint32_t>(std::stoul(form, nullptr, 16))];
				q->editorId = edid;
			} else if (!q) {
				continue;
			} else if (tag == "S") {
				std::string s;
				ls >> s;
				q->scripts.push_back(s);
			} else if (tag == "P") {
				std::string s, p;
				ls >> s >> p;
				if (auto v = ParseValue(ls)) q->props[Lower(s)][Lower(p)] = *v;
			} else if (tag == "F") {
				Fragment f;
				ls >> f.stage >> f.script >> f.function;
				q->fragments.push_back(f);
			} else if (tag == "A") {
				std::int32_t a;
				std::string  s;
				ls >> a >> s;
				q->aliasScripts[a].push_back(s);
			} else if (tag == "AP") {
				std::int32_t a;
				std::string  s, p;
				ls >> a >> s >> p;
				if (auto v = ParseValue(ls)) q->aliasProps[a][Lower(s)][Lower(p)] = *v;
			} else if (tag == "LL") {
				std::int32_t a;
				std::string  l;
				ls >> a >> l;
				q->forcedLocations[a] = static_cast<std::uint32_t>(std::stoul(l, nullptr, 16));
			} else if (tag == "LA" || tag == "RR") {
				std::int32_t a, other;
				std::string  f;
				ls >> a >> other >> f;
				(tag == "LA" ? q->fromAlias : q->locationRefs)[a] = { other, static_cast<std::uint32_t>(std::stoul(f, nullptr, 16)) };
			} else if (tag == "LK") {
				std::int32_t a;
				ls >> a;
				q->locationAliases.insert(a);
			} else if (tag == "C") {
				std::int32_t alias;
				ls >> alias;
				q->conditions[alias].push_back(ParseCondition(ls));
			} else if (tag == "SC") {
				q->startConditions.push_back(ParseCondition(ls));
			} else if (tag == "SE") {
				ls >> q->startEvent;
			} else if (tag == "E") {
				std::int32_t a;
				std::string  event, member;
				ls >> a >> event >> member;
				q->eventFills[a] = member;
			} else if (tag == "L" || tag == "U" || tag == "N") {
				std::int32_t a, at = -1;
				std::string  r;
				ls >> a >> r >> at;  // N: alias base [create-at alias]
				const auto form = static_cast<std::uint32_t>(std::stoul(r, nullptr, 16));
				(tag == "L" ? q->forcedRefs : tag == "U" ? q->uniqueActors : q->creates)[a] = form;
				if (tag == "N" && at >= 0) q->createAt[a] = at;
			} else if (tag == "X") {
				std::int32_t a, ea;
				std::string  eq;
				ls >> a >> eq >> ea;
				q->externals[a] = { static_cast<std::uint32_t>(std::stoul(eq, nullptr, 16)), ea };
			}
		}
		// Children in sibling order: each names its previous sibling.
		_storyChildren.clear();
		std::map<std::uint32_t, std::vector<std::uint32_t>> byParent;
		for (auto& [id, n] : storyNodes) byParent[n.kind == 'E' ? 0 : n.parent].push_back(id);
		for (auto& [parent, kids] : byParent) {
			std::map<std::uint32_t, std::uint32_t> after;  // previous -> node
			std::set<std::uint32_t>                siblings(kids.begin(), kids.end());
			for (auto k : kids) after[siblings.count(storyNodes[k].previous) ? storyNodes[k].previous : 0] = k;
			auto& ordered = _storyChildren[parent];
			for (auto it = after.find(0); it != after.end() && ordered.size() < kids.size(); it = after.find(ordered.back())) ordered.push_back(it->second);
			for (auto k : kids) {  // a broken chain: keep the rest in form order
				if (std::find(ordered.begin(), ordered.end(), k) == ordered.end()) ordered.push_back(k);
			}
		}
		return true;
	}

	bool Model::LoadWorld(const std::string& a_path, std::string* a_error)
	{
		std::ifstream in(a_path);
		if (!in) {
			if (a_error) *a_error = "cannot open " + a_path;
			return false;
		}
		auto hex = [](const std::string& s) { return static_cast<std::uint32_t>(std::stoul(s, nullptr, 16)); };
		auto csv = [&](const std::string& s) {
			std::vector<std::uint32_t> out;
			std::istringstream         ss(s);
			for (std::string tok; std::getline(ss, tok, ',');) if (!tok.empty()) out.push_back(hex(tok));
			return out;
		};
		for (std::string line; std::getline(in, line);) {
			std::istringstream ls(line);
			std::string        tag, a, b, c, d;
			ls >> tag >> a;
			if (tag == "T") {
				ls >> b;
				world.types[hex(a)] = b;
			} else if (tag == "R") {
				ls >> b >> c;
				auto& r = world.refs[hex(a)];
				r.base = hex(b), r.cell = hex(c);
				ls >> r.pos[0] >> r.pos[1] >> r.pos[2] >> r.rot[0] >> r.rot[1] >> r.rot[2];
				for (std::string link; ls >> link;) {
					const auto colon = link.find(':');
					r.links.emplace_back(hex(link.substr(0, colon)), hex(link.substr(colon + 1)));
				}
			} else if (tag == "C") {
				int interior = 0, persistent = 0;
				ls >> b >> c >> interior;
				auto& cell = world.cells[hex(a)];
				cell = { hex(b), hex(c), interior != 0 };
				if (std::int32_t gx, gy; ls >> gx >> gy >> persistent) cell.grid = { { gx, gy } }, cell.persistent = persistent != 0;
			} else if (tag == "L") {
				ls >> b;
				world.parentLocation[hex(a)] = hex(b);
			} else if (tag == "RT") {
				ls >> b;
				world.refTypes[hex(a)] = csv(b);
			} else if (tag == "NF") {
				ls >> b;
				std::istringstream ss(b);
				for (std::string tok; std::getline(ss, tok, ',');) {
					const auto colon = tok.find(':');
					world.npcFactions[hex(a)].emplace_back(hex(tok.substr(0, colon)), std::stoi(tok.substr(colon + 1)));
				}
			} else if (tag == "K") {
				ls >> b;
				world.keywords[hex(a)] = csv(b);
			} else if (tag == "N") {
				std::uint32_t flags = 0, tmplFlags = 0;
				std::string   voice = "0", tmpl = "0";
				ls >> b >> c >> d >> flags >> voice >> tmpl >> tmplFlags;  // voice/template: newer exports only
				world.npcs[hex(a)] = { std::stoi(b), hex(c), hex(d), flags, hex(voice), hex(tmpl), tmplFlags };
			} else if (tag == "RC") {
				std::uint32_t flags = 0;
				ls >> flags;
				world.raceFlags[hex(a)] = flags;
			} else if (tag == "RL") {
				std::int32_t rank = 0;
				ls >> b >> rank >> c;
				world.relationships.push_back({ hex(a), hex(b), hex(c), rank });
			} else if (tag == "AT") {
				std::uint32_t flags = 0;
				ls >> flags >> b;
				world.associations[hex(a)] = { flags, b };
			} else if (tag == "FR") {
				ls >> b;
				std::istringstream ss(b);
				for (std::string tok; std::getline(ss, tok, ',');) {
					const auto colon = tok.find(':');
					world.factionRelations[hex(a)].emplace_back(hex(tok.substr(0, colon)), std::stoi(tok.substr(colon + 1)));
				}
			} else if (tag == "V") {
				ls >> b;
				world.values[hex(a)] = std::stoi(b);
			} else if (tag == "SP") {
				ls >> b;
				world.spells[hex(a)] = csv(b);
			} else if (tag == "SQ") {
				ls >> b;
				world.sceneQuests[hex(a)] = hex(b);
			} else if (tag == "OW") {
				ls >> b;
				world.owners[hex(a)] = hex(b);
			} else if (tag == "O") {
				ls >> b;
				const auto i = static_cast<std::size_t>(std::stoul(a));
				if (world.loadOrder.size() <= i) world.loadOrder.resize(i + 1);
				world.loadOrder[i] = b;
			} else if (tag == "F") {
				ls >> b;
				world.lists[hex(a)] = csv(b);
			} else if (tag == "G") {
				ls >> b;
				world.globals[hex(a)] = std::stof(b);
			} else if (tag == "S") {
				ls >> b;
				world.scripts[hex(a)].push_back(b);
			} else if (tag == "P") {
				ls >> b >> c;
				if (auto v = ParseValue(ls)) world.props[hex(a)][Lower(b)][Lower(c)] = *v;
			}
		}
		for (auto& [g, v] : world.globals) globals.emplace(g, v);
		for (auto& [ref, r] : world.refs) {
			_refsByBase.emplace(r.base, ref);
			if (auto t = world.types.find(ref); t != world.types.end() && t->second == "ACHR") {
				_placedByBase.emplace(r.base, ref);
				_actors.push_back(ref);
			}
		}
		for (auto& [form, t] : world.types) {
			if (t == "LCTN") _locations.push_back(form);
		}
		for (auto& [ref, rts] : world.refTypes) {
			for (auto rt : rts) _refsByRefType.emplace(rt, ref);
		}
		for (auto& [npc, fs] : world.npcFactions) {
			for (auto& [f, rank] : fs) if (rank >= 0) _npcsByFaction[f].push_back(npc);
		}
		LocatePersistentRefs();
		for (auto& [ref, rts] : world.refTypes) {  // what a location's LCTN record lists: its references' roles
			const auto loc = EditorLocation(ref);
			for (auto rt : rts) if (loc) _refTypesInLocation.insert({ loc, rt });
		}
		for (auto& [npc, n] : world.npcs) _voices = _voices || n.voice;
		for (std::size_t k = 0; k < world.relationships.size(); ++k) {
			_relationshipsOf.emplace(world.relationships[k].a, k);
			_relationshipsOf.emplace(world.relationships[k].b, k);
		}
		return true;
	}

	std::string Model::ClassOf(std::uint32_t a_form) const
	{
		static const std::map<std::string, std::string> kClasses{
			{ "ACHR", "Actor" }, { "REFR", "ObjectReference" }, { "NPC_", "ActorBase" }, { "QUST", "Quest" }, { "CELL", "Cell" },
			{ "LCTN", "Location" }, { "KYWD", "Keyword" }, { "FLST", "FormList" }, { "GLOB", "GlobalVariable" }, { "FACT", "Faction" },
			{ "SCEN", "Scene" }, { "MESG", "Message" }, { "SPEL", "Spell" }, { "MGEF", "MagicEffect" }, { "WEAP", "Weapon" },
			{ "ARMO", "Armor" }, { "MISC", "MiscObject" }, { "BOOK", "Book" }, { "KEYM", "Key" }, { "ALCH", "Potion" },
			{ "INGR", "Ingredient" }, { "LVLI", "LeveledItem" }, { "LVLN", "LeveledActor" }, { "SOUN", "Sound" }, { "WRLD", "WorldSpace" },
			{ "RACE", "Race" }, { "ACTI", "Activator" }, { "CONT", "Container" }, { "DOOR", "Door" }, { "FURN", "Furniture" },
			{ "IMAD", "ImageSpaceModifier" }, { "IDLE", "Idle" }, { "PACK", "Package" }, { "OTFT", "Outfit" }, { "TOPI", "TopicInfo" },
			{ "INFO", "TopicInfo" }, { "DIAL", "Topic" }, { "MUSC", "MusicType" }, { "SHOU", "Shout" }, { "WOOP", "WordOfPower" },
			{ "AMMO", "Ammo" }, { "SCRL", "Scroll" }, { "SLGM", "SoulGem" }, { "LIGH", "Light" }, { "STAT", "Static" },
			{ "WTHR", "Weather" }, { "EFSH", "EffectShader" }, { "RFCT", "VisualEffect" }, { "ENCH", "Enchantment" }, { "PERK", "Perk" },
			{ "CLAS", "Class" }, { "ASTP", "AssociationType" }, { "EXPL", "Explosion" }, { "HAZD", "Hazard" }, { "PROJ", "Projectile" },
			{ "TACT", "TalkingActivator" }, { "FLOR", "Flora" }, { "TREE", "TreeObject" }, { "SNDR", "SoundDescriptor" }, { "ENCZ", "EncounterZone" },
		};
		if (a_form == kPlayerRef) return "Actor";
		if (auto c = _created.find(a_form); c != _created.end()) {  // a runtime reference: an actor if its base is an NPC
			auto t = world.types.find(c->second.base);
			return t != world.types.end() && t->second == "NPC_" ? "Actor" : "ObjectReference";
		}
		auto it = world.types.find(a_form);
		if (it == world.types.end()) return {};
		auto c = kClasses.find(it->second);
		return c == kClasses.end() ? std::string() : c->second;
	}

	bool Model::IsA(const Handle& a_h, const std::string& a_type)
	{
		if (a_h.alias >= 0) {  // an alias handle: ReferenceAlias / LocationAlias / Alias
			return Lower(a_type).find("alias") != std::string::npos;
		}
		const auto cls = ClassOf(a_h.form);
		if (cls.empty() || !_vm) {
			return true;  // unknown (runtime-created or placeholder): don't break scripts on missing data
		}
		return _vm->Extends(cls, a_type);
	}

	std::vector<std::string> Model::ScriptsOn(const Handle& a_h)
	{
		auto it = bindings.find(a_h.form);
		if (it == bindings.end()) {
			// A placed reference runs its base object's scripts plus its own (most specific last).
			std::vector<std::string> out;
			if (auto r = world.refs.find(a_h.form); r != world.refs.end()) {
				if (auto b = world.scripts.find(r->second.base); b != world.scripts.end()) out = b->second;
			}
			if (auto s = world.scripts.find(a_h.form); s != world.scripts.end()) {
				for (auto& name : s->second) {
					if (std::find_if(out.begin(), out.end(), [&](const std::string& o) { return Lower(o) == Lower(name); }) == out.end()) out.push_back(name);
				}
			}
			return out;
		}
		if (a_h.alias < 0) {
			return it->second.scripts;
		}
		auto al = it->second.aliasScripts.find(a_h.alias);
		return al == it->second.aliasScripts.end() ? std::vector<std::string>{} : al->second;
	}

	std::optional<Value> Model::PropertyValue(const Handle& a_h, const std::string& a_script, const std::string& a_prop)
	{
		auto it = bindings.find(a_h.form);
		if (it == bindings.end()) {
			// The reference's own value wins over its base object's (the plugin's override rule).
			auto lookup = [&](std::uint32_t a_form) -> std::optional<Value> {
				auto f = world.props.find(a_form);
				if (f == world.props.end()) return std::nullopt;
				auto s = f->second.find(Lower(a_script));
				if (s == f->second.end()) return std::nullopt;
				auto p = s->second.find(Lower(a_prop));
				return p == s->second.end() ? std::nullopt : std::optional(p->second);
			};
			if (auto v = lookup(a_h.form)) return v;
			if (auto r = world.refs.find(a_h.form); r != world.refs.end()) return lookup(r->second.base);
			return std::nullopt;
		}
		const auto& props = a_h.alias < 0 ? it->second.props : it->second.aliasProps[a_h.alias];
		auto        s = props.find(Lower(a_script));
		if (s == props.end()) {
			return std::nullopt;
		}
		auto p = s->second.find(Lower(a_prop));
		return p == s->second.end() ? std::nullopt : std::optional(p->second);
	}

	std::string Model::Name(std::uint32_t a_quest)
	{
		auto it = bindings.find(a_quest);
		return it != bindings.end() && it->second.editorId != "-" ? it->second.editorId : Hex(a_quest);
	}

	std::uint32_t Model::Fill(std::uint32_t a_quest, std::int32_t a_alias)
	{
		auto& qs = quests[a_quest];
		if (auto it = qs.fills.find(a_alias); it != qs.fills.end()) {
			return it->second;
		}
		if (!placeholderFills && qs.unfillable.count(a_alias)) {
			return 0;  // already tried (a condition can ask once per candidate)
		}
		std::uint32_t ref = 0;
		const char*   kind = "unfilled";
		if (auto b = bindings.find(a_quest); b != bindings.end()) {
			auto& qb = b->second;
			if (auto f = qb.forcedRefs.find(a_alias); f != qb.forcedRefs.end()) {
				ref = f->second, kind = "forced";
			} else if (auto u = qb.uniqueActors.find(a_alias); u != qb.uniqueActors.end()) {
				if (auto p = _placedByBase.find(u->second); p != _placedByBase.end()) ref = p->second, kind = "unique actor";
			} else if (auto x = qb.externals.find(a_alias); x != qb.externals.end()) {
				if (x->second.first != a_quest) ref = Fill(x->second.first, x->second.second), kind = "external";
			} else if (auto l = qb.forcedLocations.find(a_alias); l != qb.forcedLocations.end()) {
				ref = l->second, kind = "forced location";
			} else if (auto fa = qb.fromAlias.find(a_alias); fa != qb.fromAlias.end()) {
				// The location of one of this quest's references, climbing to the one with the keyword.
				qs.fills[a_alias] = 0;
				std::uint32_t loc = EditorLocation(Fill(a_quest, fa->second.first));
				qs.fills.erase(a_alias);
				for (int depth = 0; depth < 16 && loc && fa->second.second; ++depth) {
					auto kw = world.keywords.find(loc);
					if (kw != world.keywords.end() && std::find(kw->second.begin(), kw->second.end(), fa->second.second) != kw->second.end()) break;
					auto p = world.parentLocation.find(loc);
					loc = p == world.parentLocation.end() ? 0 : p->second;
				}
				if (loc) ref = loc, kind = "alias location";
			} else if (auto lr = qb.locationRefs.find(a_alias); lr != qb.locationRefs.end()) {
				// "<Location>'s <Ref Type>": a reference of that type inside the location alias's location.
				qs.fills[a_alias] = 0;
				const auto loc = Fill(a_quest, lr->second.first);
				qs.fills.erase(a_alias);
				auto conds = qb.conditions.find(a_alias);
				for (auto [it, end] = _refsByRefType.equal_range(lr->second.second); it != end && !ref; ++it) {
					if (loc && !InLocation(EditorLocation(it->second), loc)) continue;
					if (conds != qb.conditions.end() && !Evaluate(a_quest, conds->second, it->second)) continue;
					ref = it->second, kind = "location ref type";
				}
			} else if (auto c = qb.creates.find(a_alias); c != qb.creates.end()) {
				ref = _nextRef++, kind = "created";
				auto ca = qb.createAt.find(a_alias);  // placed at another alias's reference (ALCA), if the plugin says so
				_created[ref] = { c->second, 0, a_quest, ca != qb.createAt.end() && ca->second != a_alias ? ca->second : -1 };
				Event("create " + Hex(c->second) + " -> " + Hex(ref) + " for " + Name(a_quest) + " alias " + std::to_string(a_alias));
			}
		}
		if (!ref) {  // find matching reference: the first candidate that passes the alias's conditions
			if (auto b = bindings.find(a_quest); b != bindings.end()) {
				if (auto c = b->second.conditions.find(a_alias); c != b->second.conditions.end()) {
					qs.fills[a_alias] = 0;  // guards recursion (conditions that reference this alias)
					ref = FindMatching(a_quest, a_alias, c->second);
					qs.fills.erase(a_alias);
					if (ref) kind = "conditions";
				}
			}
		}
		if (!ref && placeholderFills) {  // location / near-alias / unmatched fills: still to do
			ref = _nextRef++;
			++placeholders;
			kind = "placeholder";
			placeholderAliases.emplace_back(a_quest, a_alias);
			_placeholderRefs.insert(ref);
		}
		++fillsByKind[kind];
		if (ref) {
			qs.fills[a_alias] = ref;
		} else {
			qs.unfillable.insert(a_alias);
		}
		return ref;
	}

	// Exterior persistent references are stored in their worldspace's persistent cell, which has no
	// location; the game places them by position, in the grid cell (4096 units square) they stand in.
	// Exports without cell grids: a cell whose references all stand in one square is that square's cell.
	void Model::LocatePersistentRefs()
	{
		constexpr float kCell = 4096.0f;
		auto square = [&](const WorldData::Ref& r) { return std::pair(static_cast<std::int32_t>(std::floor(r.pos[0] / kCell)), static_cast<std::int32_t>(std::floor(r.pos[1] / kCell))); };
		std::map<std::uint32_t, std::map<std::pair<std::int32_t, std::int32_t>, std::uint32_t>> seen;  // cell -> square -> refs
		bool haveGrids = false;
		for (auto& [id, c] : world.cells) haveGrids = haveGrids || c.grid.has_value();
		if (!haveGrids) {
			for (auto& [id, r] : world.refs) {
				auto c = world.cells.find(r.cell);
				if (c != world.cells.end() && !c->second.interior && c->second.world) ++seen[r.cell][square(r)];
			}
		}
		std::map<std::tuple<std::uint32_t, std::int32_t, std::int32_t>, std::pair<std::uint32_t, std::uint32_t>> byGrid;  // -> (cell, weight)
		std::set<std::uint32_t> gridCells;
		for (auto& [id, c] : world.cells) {
			if (c.interior || !c.world || c.persistent) continue;
			std::pair<std::int32_t, std::int32_t> g;
			std::uint32_t weight = 1;
			if (c.grid) {
				g = *c.grid;
			} else {
				auto s = seen.find(id);
				if (s == seen.end()) continue;
				std::uint32_t total = 0, best = 0;
				for (auto& [sq, n] : s->second) {
					total += n;
					if (n > best) best = n, g = sq;
				}
				if (best * 10 < total * 9) continue;  // spread over many squares: a persistent cell
				weight = best;
			}
			gridCells.insert(id);
			auto& slot = byGrid[{ c.world, g.first, g.second }];
			if (weight > slot.second) slot = { id, weight };
		}
		for (auto& [id, r] : world.refs) {
			auto c = world.cells.find(r.cell);
			if (c == world.cells.end() || c->second.interior || !c->second.world || c->second.location || gridCells.count(r.cell)) continue;
			const auto [gx, gy] = square(r);
			auto g = byGrid.find({ c->second.world, gx, gy });
			if (g == byGrid.end()) continue;
			if (const auto loc = world.cells[g->second.first].location) _persistentLocation[id] = loc;
		}
	}

	std::uint32_t Model::EditorLocation(std::uint32_t a_ref)
	{
		if (auto t = world.types.find(a_ref); t != world.types.end() && t->second == "LCTN") return a_ref;  // a location is in itself
		if (_created.count(a_ref)) a_ref = PlacedAt(a_ref);  // a runtime reference is where it was placed
		if (auto p = _persistentLocation.find(a_ref); p != _persistentLocation.end()) return p->second;
		auto r = world.refs.find(a_ref);
		if (r == world.refs.end()) return 0;
		auto c = world.cells.find(r->second.cell);
		return c == world.cells.end() ? 0 : c->second.location;
	}

	bool Model::InLocation(std::uint32_t a_loc, std::uint32_t a_within) const
	{
		for (int depth = 0; depth < 16 && a_loc; ++depth) {
			if (a_loc == a_within) return true;
			auto it = world.parentLocation.find(a_loc);
			a_loc = it == world.parentLocation.end() ? 0 : it->second;
		}
		return false;
	}

	std::uint32_t Model::LocationWithKeyword(std::uint32_t a_loc, std::uint32_t a_keyword) const
	{
		for (int depth = 0; depth < 16 && a_loc && a_keyword; ++depth) {
			auto kw = world.keywords.find(a_loc);
			if (kw != world.keywords.end() && std::find(kw->second.begin(), kw->second.end(), a_keyword) != kw->second.end()) return a_loc;
			auto p = world.parentLocation.find(a_loc);
			a_loc = p == world.parentLocation.end() ? 0 : p->second;
		}
		return a_keyword ? 0 : a_loc;
	}

	std::uint32_t Model::PlacedAt(std::uint32_t a_ref)
	{
		for (int depth = 0; depth < 8; ++depth) {
			auto c = _created.find(a_ref);
			if (c == _created.end()) break;
			if (c->second.atAlias >= 0) {  // a created alias: where its create-at alias is (filled now, as the game has it)
				// Only a real fill helps: a stand-in has no location either, so none is made for this.
				const auto at = c->second.atAlias;
				const bool stand = std::exchange(placeholderFills, false);
				c->second.atAlias = -1;
				c->second.at = Fill(c->second.quest, at);
				placeholderFills = stand;
			}
			a_ref = c->second.at;
		}
		return a_ref;
	}

	std::uint32_t Model::BaseOf(std::uint32_t a_ref) const
	{
		if (a_ref == kPlayerRef) return kPlayerBase;
		if (auto c = _created.find(a_ref); c != _created.end()) return c->second.base;
		auto r = world.refs.find(a_ref);
		return r != world.refs.end() ? r->second.base : a_ref;
	}

	const WorldData::Npc* Model::Traits(std::uint32_t a_base) const
	{
		auto it = world.npcs.find(a_base);
		for (int depth = 0; depth < 8 && it != world.npcs.end() && (it->second.tmplFlags & 0x1) && it->second.tmpl; ++depth) {
			auto t = world.npcs.find(it->second.tmpl);
			if (t == world.npcs.end()) return nullptr;  // a leveled-list template: traits depend on the roll
			it = t;
		}
		return it == world.npcs.end() ? nullptr : &it->second;
	}

	// A flag scripts can change on the actor base (SetEssential...); unset, it's the plugin's ACBS flag.
	bool Model::ActorFlag(std::uint32_t a_ref, std::uint32_t a_acbs, std::optional<bool> RefState::* a_set)
	{
		const auto base = BaseOf(a_ref);
		for (auto f : { a_ref, base }) {
			if (auto it = refs.find(f); it != refs.end() && (it->second.*a_set)) return *(it->second.*a_set);
		}
		auto n = world.npcs.find(base);
		return n != world.npcs.end() && (n->second.flags & a_acbs);
	}

	std::set<std::uint32_t> Model::FactionsOf(std::uint32_t a_ref)
	{
		std::set<std::uint32_t> out;
		if (auto f = world.npcFactions.find(BaseOf(a_ref)); f != world.npcFactions.end()) {
			for (auto& [fa, rank] : f->second) if (rank >= 0) out.insert(fa);
		}
		if (auto it = refs.find(a_ref); it != refs.end()) {
			for (auto& [fa, rank] : it->second.factions) if (rank >= 0) out.insert(fa);  // added by scripts
		}
		return out;
	}

	// How two actors' factions regard each other (0 neutral, 1 enemy, 2 ally, 3 friend). A relation set on
	// either faction counts (plugins often list it on one side only); any enemy relation wins, then the warmest.
	std::optional<std::int32_t> Model::FactionReaction(std::uint32_t a_ref, std::uint32_t a_other)
	{
		if (world.factionRelations.empty()) return std::nullopt;  // an export without faction relations
		const auto   mine = FactionsOf(a_ref), theirs = FactionsOf(a_other);
		std::int32_t best = 0;
		for (const auto* side : { &mine, &theirs }) {
			const auto& others = side == &mine ? theirs : mine;
			for (auto f : *side) {
				auto it = world.factionRelations.find(f);
				if (it == world.factionRelations.end()) continue;
				for (auto& [other, reaction] : it->second) {
					if (!others.count(other)) continue;
					if (reaction == 1) return 1;
					best = std::max(best, reaction);
				}
			}
		}
		return best;
	}

	// A relationship between two actors (by their bases) that a_match accepts; a_ordered: a_ref must be
	// its first NPC (the parent, for parent/child associations).
	const WorldData::Relationship* Model::FindRelationship(std::uint32_t a_ref, std::uint32_t a_other, bool a_ordered,
		const std::function<bool(const WorldData::Relationship&)>& a_match) const
	{
		const auto mine = BaseOf(a_ref), theirs = a_other ? BaseOf(a_other) : 0;
		for (auto [it, end] = _relationshipsOf.equal_range(mine); it != end; ++it) {
			const auto& r = world.relationships[it->second];
			const auto  other = r.a == mine ? r.b : r.a;
			if (a_ordered && r.a != mine) continue;
			if ((!theirs || other == theirs) && a_match(r)) return &r;
		}
		return nullptr;
	}

	std::int32_t Model::RelationshipRank(std::uint32_t a_ref, std::uint32_t a_other)
	{
		if (auto it = refs.find(a_ref); it != refs.end()) {
			if (auto r = it->second.relationships.find(a_other); r != it->second.relationships.end()) return r->second;  // set by a script
		}
		auto* r = FindRelationship(a_ref, a_other, false, [](const WorldData::Relationship&) { return true; });
		return r ? r->rank : 0;
	}

	// The value of one condition function for a subject; nullopt if the function isn't implemented.
	std::optional<float> Model::ConditionValue(std::uint32_t a_quest, const Condition& a_c, std::uint32_t a_s)
	{
		std::uint32_t p1 = a_c.p1;
		if (a_c.useAliases) p1 = Fill(a_quest, static_cast<std::int32_t>(a_c.p1));  // parameter names an alias of this quest
		auto        r = world.refs.find(a_s);
		const auto  base = BaseOf(a_s);
		auto        npc = world.npcs.find(base);
		const auto* traits = Traits(base);
		auto        b = [](bool v) { return std::optional<float>(v ? 1.0f : 0.0f); };
		// The family flag lives on the association type (ASTP); parent/child is the one called "ParentChild".
		auto family = [this](const WorldData::Relationship& rel) {
			auto it = world.associations.find(rel.association);
			return it != world.associations.end() && (it->second.first & 0x1);
		};
		auto parentChild = [this](const WorldData::Relationship& rel) {
			auto it = world.associations.find(rel.association);
			return it != world.associations.end() && Lower(it->second.second) == "parentchild";
		};
		auto        hasKw = [&](std::uint32_t f, std::uint32_t kw) {
            auto it = world.keywords.find(f);
            return it != world.keywords.end() && std::find(it->second.begin(), it->second.end(), kw) != it->second.end();
		};
		switch (a_c.func) {
		case 1: {  // GetDistance
			auto o = world.refs.find(p1);
			if (r == world.refs.end() || o == world.refs.end()) return 1e9f;
			const float dx = r->second.pos[0] - o->second.pos[0], dy = r->second.pos[1] - o->second.pos[1], dz = r->second.pos[2] - o->second.pos[2];
			return std::sqrt(dx * dx + dy * dy + dz * dz);
		}
		case 18:  // GetCurrentTime: the hour of the day, on the same clock as Utility.GetCurrentGameTime (timescale 20)
			return static_cast<float>(std::fmod((_vm ? _vm->Now() : 0.0) * 20.0 / 3600.0, 24.0));
		case 46: return b(refs[a_s].dead);                       // GetDead
		case 56: {  // GetQuestRunning
			auto q = quests.find(p1);
			return b(q != quests.end() && q->second.running);
		}
		case 58: {  // GetStage
			auto q = quests.find(p1);
			return static_cast<float>(q != quests.end() ? q->second.stage : 0);
		}
		case 59: {  // GetStageDone(quest, stage)
			auto q = quests.find(p1);
			return b(q != quests.end() && q->second.done.count(static_cast<std::int32_t>(a_c.p2)));
		}
		case 66: case 289: case 590: return 0.0f;                 // GetShouldAttack, IsInCombat, IsInScene
		case 67: return b(r != world.refs.end() && r->second.cell == p1);  // GetInCell
		case 69: return b(traits && traits->race == p1);         // GetIsRace
		case 70: return b(traits && (traits->flags & 0x1) == p1);  // GetIsSex (0 male, 1 female)
		case 71: {  // GetInFaction
			if (refs[a_s].factions.count(p1)) return 1.0f;
			auto f = world.npcFactions.find(base);
			if (f != world.npcFactions.end()) for (auto& [fa, rank] : f->second) if (fa == p1 && rank >= 0) return 1.0f;
			return 0.0f;
		}
		case 72: return b(base == p1 || a_s == p1);                // GetIsID
		case 74: return globals[p1];                              // GetGlobalValue
		case 80: return static_cast<float>(npc != world.npcs.end() ? std::max(1, npc->second.level) : 1);  // GetLevel
		case 136: return b(a_s == p1);                            // GetIsReference
		case 180: case 181: {  // HasSameEditorLocAsRef(ref, keyword), HasSameEditorLocAsRefAlias(alias, keyword)
			// "Same location" at the level the keyword names: the same hold for LocTypeHold, the same city...
			const auto other = a_c.func == 180 ? p1 : Fill(a_quest, static_cast<std::int32_t>(a_c.p1));
			const auto mine = LocationWithKeyword(EditorLocation(a_s), a_c.p2), theirs = LocationWithKeyword(EditorLocation(other), a_c.p2);
			return b(mine && mine == theirs);
		}
		case 258:  // HasAssociationType(actor, association)
			if (world.relationships.empty()) break;  // an export without relationships: unknown
			return b(p1 && FindRelationship(a_s, p1, false, [&](const WorldData::Relationship& rel) { return rel.association == a_c.p2; }));
		case 259:  // HasFamilyRelationship(actor)
			if (world.relationships.empty()) break;
			return b(p1 && FindRelationship(a_s, p1, false, family));
		case 261:  // HasParentRelationship(actor): the subject is the actor's parent
			if (world.relationships.empty()) break;
			return b(p1 && FindRelationship(a_s, p1, true, parentChild));
		case 300: {  // IsInInterior
			auto c = r != world.refs.end() ? world.cells.find(r->second.cell) : world.cells.end();
			return b(c != world.cells.end() && c->second.interior);
		}
		case 310: {  // GetInWorldspace
			auto c = r != world.refs.end() ? world.cells.find(r->second.cell) : world.cells.end();
			return b(c != world.cells.end() && c->second.world == p1);
		}
		case 353: return b(a_s == kPlayerRef || (world.types.count(a_s) && world.types[a_s] == "ACHR"));  // IsActor
		case 354: return b(ActorFlag(a_s, 0x2, &RefState::essential));    // IsEssential
		case 365: {  // IsChild (the race's child flag)
			if (world.raceFlags.empty()) break;
			auto rf = traits ? world.raceFlags.find(traits->race) : world.raceFlags.end();
			return b(rf != world.raceFlags.end() && (rf->second & 0x4));
		}
		case 359: case 565: return b(InLocation(EditorLocation(a_s), p1));  // GetInCurrentLoc, GetIsEditorLocation
		case 360: case 567:  // GetInCurrentLocAlias, GetIsEditorLocAlias
			return b(InLocation(EditorLocation(a_s), Fill(a_quest, static_cast<std::int32_t>(a_c.p1))));
		case 403: return static_cast<float>(RelationshipRank(a_s, p1));  // GetRelationshipRank
		case 426: {  // GetIsVoiceType(voice type or form list of them)
			if (!_voices || !traits) break;  // no voice data, or a leveled template: unknown
			auto& l = world.lists[p1];
			return b(traits->voice && (traits->voice == p1 || std::find(l.begin(), l.end(), traits->voice) != l.end()));
		}
		case 444: {  // GetInCurrentLocFormList
			auto& l = world.lists[p1];
			for (auto loc : l) if (InLocation(EditorLocation(a_s), loc)) return 1.0f;
			return 0.0f;
		}
		case 449:  // GetFactionRelation(actor): 0 neutral, 1 enemy, 2 ally, 3 friend
			if (auto v = FactionReaction(a_s, p1)) return static_cast<float>(*v);
			break;
		case 476: return b(ActorFlag(a_s, 0x800, &RefState::protectedFlag));  // IsProtected
		case 503: case 555: return 1.0f;                          // GetAllowWorldInteractions, HasLoaded3D (servable)
		case 560: return b(hasKw(a_s, p1) || hasKw(base, p1));    // HasKeyword
		case 563: {  // LocationHasRefType: the location (or the subject's) has a reference in that role
			const auto loc = world.types.count(a_s) && world.types[a_s] == "LCTN" ? a_s : EditorLocation(a_s);
			return b(_refTypesInLocation.count({ loc, p1 }) > 0);
		}
		case 561: {  // HasRefType
			auto it = world.refTypes.find(a_s);
			return b(it != world.refTypes.end() && std::find(it->second.begin(), it->second.end(), p1) != it->second.end());
		}
		case 562: {  // LocationHasKeyword: the subject's location (or the subject, if it is a location)
			const auto loc = world.types.count(a_s) && world.types[a_s] == "LCTN" ? a_s : EditorLocation(a_s);
			return b(hasKw(loc, p1));
		}
		case 566: return b(Fill(a_quest, static_cast<std::int32_t>(a_c.p1)) == a_s);  // GetIsAliasRef
		case 576: {  // GetEventData(function, member, data): p1 = function | member << 16, p2 = the data
			if (!_event) break;
			const auto member = Member(a_c.p1 >> 16);
			if (auto v = _event->values.find(member); (a_c.p1 & 0xFFFF) == 2 && v != _event->values.end()) return v->second;  // GetValue
			auto f = _event->forms.find(member);
			if (f == _event->forms.end()) return b(false);  // the event has no such data
			const auto form = f->second, fbase = BaseOf(form);
			switch (a_c.p1 & 0xFFFF) {
			case 0: return b(form == a_c.p2 || fbase == a_c.p2);  // GetIsID
			case 1: {                                            // IsInList
				auto& l = world.lists[a_c.p2];
				return b(std::find(l.begin(), l.end(), form) != l.end() || std::find(l.begin(), l.end(), fbase) != l.end());
			}
			case 3: return b(hasKw(form, a_c.p2) || hasKw(fbase, a_c.p2));  // HasKeyword
			case 4: {                                                      // GetItemValue
				auto v = world.values.find(fbase);
				if (v == world.values.end()) break;
				return static_cast<float>(v->second);
			}
			default: break;
			}
			break;
		}
		case 641: return b(npc != world.npcs.end() && (npc->second.flags & 0x20));  // IsUnique
		case 650: {  // IsLinkedTo(ref, keyword)
			if (r == world.refs.end()) return 0.0f;
			for (auto& [kw, target] : r->second.links) if (target == p1 && kw == a_c.p2) return 1.0f;
			return 0.0f;
		}
		case 651: {  // GetKeywordDataForCurrentLocation
			auto it = _keywordData.find({ EditorLocation(a_s), p1 });
			return static_cast<float>(it == _keywordData.end() ? 0 : it->second);
		}
		default:
			break;
		}
		++conditionsUnknown[a_c.func];  // not implemented, or the export lacks its data
		return std::nullopt;
	}

	bool Model::Evaluate(std::uint32_t a_quest, const std::vector<Condition>& a_conds, std::uint32_t a_subject)
	{
		bool all = true, any = false;
		for (std::size_t k = 0; k < a_conds.size(); ++k) {
			const auto& c = a_conds[k];
			auto subject = c.runOn == 2 ? c.ref : a_subject;  // 2: a specific reference
			bool known = c.runOn == 0 || c.runOn == 2;
			if (c.runOn == 7 && _event) {  // 7: a member of the story event being dispatched
				auto m = _event->forms.find(Member(static_cast<std::uint32_t>(c.p3)));
				if (m != _event->forms.end()) subject = m->second, known = true;
			}
			bool pass = true;  // unknown functions and run-ons pass (counted)
			if (known) {
				if (auto v = ConditionValue(a_quest, c, subject)) {
					const float want = c.global ? globals[c.global] : c.value;
					switch (c.op) {
					case 0: pass = *v == want; break;
					case 1: pass = *v != want; break;
					case 2: pass = *v > want; break;
					case 3: pass = *v >= want; break;
					case 4: pass = *v < want; break;
					case 5: pass = *v <= want; break;
					default: break;
					}
				}
			}
			any = any || pass;
			if (!c.orNext || k + 1 == a_conds.size()) {  // end of an OR group
				all = all && any;
				any = false;
			}
		}
		return all;
	}

	std::uint32_t Model::FindMatching(std::uint32_t a_quest, std::int32_t a_alias, const std::vector<Condition>& a_conds)
	{
		// Narrow the candidates with the most selective subject condition, then test them all.
		std::vector<std::uint32_t> candidates;
		auto                       wants = [](const Condition& c) { return c.runOn == 0 && c.op == 0 && c.value == 1.0f && !c.global && !c.useAliases; };
		// The references a "== 1" test names outright: GetIsReference, GetIsID (placed refs of that base),
		// HasRefType, GetInFaction (placed actors of the faction's NPCs).
		auto names = [this](const Condition& c, std::vector<std::uint32_t>& a_out) {
			switch (c.func) {
			case 136: a_out.push_back(c.p1); return true;
			case 72:
				for (auto [it, end] = _refsByBase.equal_range(c.p1); it != end; ++it) a_out.push_back(it->second);
				if (world.refs.count(c.p1)) a_out.push_back(c.p1);
				return true;
			case 561:
				for (auto [it, end] = _refsByRefType.equal_range(c.p1); it != end; ++it) a_out.push_back(it->second);
				return true;
			case 71:
				for (auto npc : _npcsByFaction[c.p1])
					for (auto [it, end] = _refsByBase.equal_range(npc); it != end; ++it) a_out.push_back(it->second);
				return true;
			default: return false;
			}
		};
		// An OR group made only of such tests ("is Lucan OR is Camilla", "a boss chest OR a boss"): their union.
		for (std::size_t k = 0; k < a_conds.size() && candidates.empty(); ++k) {
			std::size_t end = k;
			while (end + 1 < a_conds.size() && a_conds[end].orNext) ++end;  // the group is [k, end] (a last OR has no partner)
			if (end == k) continue;
			std::vector<std::uint32_t> group;
			bool                       all = true;
			for (std::size_t j = k; j <= end && all; ++j) all = wants(a_conds[j]) && names(a_conds[j], group);
			if (all) candidates = std::move(group);
			k = end;
		}
		for (const auto& c : a_conds) {  // else one such test on its own
			if (!candidates.empty()) break;
			if (wants(c) && !c.orNext && names(c, candidates)) break;
		}
		if (candidates.empty() && bindings[a_quest].locationAliases.count(a_alias)) {
			candidates = _locations;  // a location alias: conditions are about locations
		}
		if (candidates.empty()) {
			for (const auto& c : a_conds) {  // an actor condition: search the placed actors
				if (c.runOn == 0 && (c.func == 69 || c.func == 80 || c.func == 46 || c.func == 353 || c.func == 641 || c.func == 71)) {
					candidates = _actors;
					break;
				}
			}
		}
		if (candidates.empty()) {
			++fillNoCandidates;
			return 0;
		}
		std::set<std::uint32_t> taken;  // one reference per quest (aliases default to "no reuse")
		for (auto& [al, f] : quests[a_quest].fills) if (al != a_alias && f) taken.insert(f);
		for (auto ref : candidates) {
			if (!taken.count(ref) && Evaluate(a_quest, a_conds, ref)) return ref;
		}
		++fillNoneMatched;
		for (const auto& c : a_conds) {  // diagnose with the first candidate: which condition rejects it?
			if (Evaluate(a_quest, { c }, candidates.front())) continue;
			++failedBy[c.func];
			break;
		}
		return 0;
	}

	bool Model::StartWithEvent(Vm* a_vm, std::uint32_t a_quest, const StoryEvent& a_event)
	{
		if (quests[a_quest].running) return false;
		const auto* prev = std::exchange(_event, &a_event);
		auto        b = bindings.find(a_quest);
		bool        ok = true;
		if (b != bindings.end()) {
			// Its own Story Manager conditions (about the player and the event), then every event alias must
			// get its data (and pass that alias's conditions).
			ok = Evaluate(a_quest, b->second.startConditions, kPlayerRef);
			for (auto& [alias, member] : b->second.eventFills) {
				if (!ok) break;
				auto f = a_event.forms.find(member);
				ok = f != a_event.forms.end() && f->second;
				auto conds = b->second.conditions.find(alias);
				if (ok && conds != b->second.conditions.end()) ok = Evaluate(a_quest, conds->second, f->second);
			}
		}
		_event = prev;
		if (!ok || !a_vm) return ok;
		auto& qs = quests[a_quest];
		if (b != bindings.end()) {
			for (auto& [alias, member] : b->second.eventFills) {
				const auto form = a_event.forms.at(member);
				qs.fills[alias] = form;
				if (_placeholderRefs.count(form)) {  // the sender's own stand-in, passed on: still a placeholder
					++placeholders, ++fillsByKind["placeholder"];
					placeholderAliases.emplace_back(a_quest, alias);
				} else {
					++fillsByKind["story event"];
				}
			}
		}
		++storyStarts;
		Event("story " + a_event.type + " starts " + Name(a_quest));
		Start(*a_vm, a_quest);
		return true;
	}

	std::pair<bool, bool> Model::TryStoryNode(Vm* a_vm, std::uint32_t a_node, const StoryEvent& a_event, std::uint32_t a_only,
		std::vector<std::uint32_t>& a_started)
	{
		auto it = storyNodes.find(a_node);
		if (it == storyNodes.end()) return { false, false };
		const auto& n = it->second;
		if (n.kind == 'E' && n.event != a_event.type) return { false, false };
		const auto* prev = std::exchange(_event, &a_event);
		const bool  pass = Evaluate(0, n.conditions, kPlayerRef);
		_event = prev;
		if (!pass) return { false, false };
		if (n.kind == 'Q') {
			// Quest flags (DNAM high half): 0x2 shares the event (siblings still get it), 0x4 start up to MNAM quests.
			const bool        shares = n.flags & (0x2u << 16);
			const std::size_t limit = (n.flags & (0x4u << 16)) && n.numQuests ? n.numQuests : 1;
			std::size_t       count = 0;
			for (auto& [quest, qflags] : n.quests) {
				if ((a_only && quest != a_only) || !StartWithEvent(a_vm, quest, a_event)) continue;
				a_started.push_back(quest);
				if (++count >= limit) break;
			}
			return { count > 0, count > 0 && !shares };
		}
		bool any = false;  // event and branch nodes: children in order until one takes the event
		for (auto child : _storyChildren[a_node]) {
			auto [started, consumed] = TryStoryNode(a_vm, child, a_event, a_only, a_started);
			any = any || started;
			if (consumed) return { true, true };
		}
		return { any, false };
	}

	std::vector<std::uint32_t> Model::SendStoryEvent(Vm& a_vm, const StoryEvent& a_event)
	{
		std::vector<std::uint32_t> started;
		for (auto root : _storyChildren[0]) {
			if (TryStoryNode(&a_vm, root, a_event, 0, started).second) break;
		}
		return started;
	}

	bool Model::StartFromStory(Vm& a_vm, std::uint32_t a_quest)
	{
		auto b = bindings.find(a_quest);
		if (b == bindings.end() || b->second.startEvent.empty() || storyNodes.empty() || quests[a_quest].running) return false;
		const auto& type = b->second.startEvent;
		auto        reaches = [&](const StoryEvent& ev) {  // a dry run: would this event start the quest?
            std::vector<std::uint32_t> started;
            for (auto root : _storyChildren[0]) {
                if (TryStoryNode(nullptr, root, ev, a_quest, started).first) return true;
            }
            return false;
		};
		auto start = [&](const StoryEvent& ev) {
			std::vector<std::uint32_t> started;
			for (auto root : _storyChildren[0]) {
				if (TryStoryNode(&a_vm, root, ev, a_quest, started).first) return true;
			}
			return false;
		};
		auto real = [this](const StoryEvent& ev) {  // only world data: no stand-ins from the sender's placeholders
			return std::all_of(ev.forms.begin(), ev.forms.end(), [this](auto& m) { return m.second == kPlayerRef || world.types.count(m.second); });
		};
		for (auto it = storyEventsSent.rbegin(); it != storyEventsSent.rend(); ++it) {  // events scripts really sent
			if (it->type == type && real(*it) && reaches(*it)) return start(*it);
		}
		if (type == "CLOC") {  // the player arriving somewhere: the first location the tree accepts
			for (auto loc : _locations) {
				StoryEvent ev{ "CLOC", { { "R1", kPlayerRef }, { "L2", loc } }, {} };
				if (reaches(ev)) return start(ev);
			}
		}
		return false;
	}

	// The game initialises every quest's scripts (OnInit) before anything can reach them; a script that
	// touches another quest's script first gets it initialised. A quest's own Start does it otherwise.
	void Model::InstanceCreated(const Handle& a_h, const std::string&)
	{
		if (a_h.alias >= 0 || !_vm || !bindings.count(a_h.form)) return;
		auto& qs = quests[a_h.form];
		if (qs.initialized) return;
		qs.initialized = true;
		_vm->SendEvent({ a_h.form, -1 }, "OnInit");
	}

	bool Model::Start(Vm& a_vm, std::uint32_t a_quest)
	{
		auto& qs = quests[a_quest];
		if (qs.running) {
			return true;
		}
		qs.running = true, qs.initialized = true;
		Event("start " + Name(a_quest));
		a_vm.SendEvent({ a_quest, -1 }, "OnInit");
		if (auto b = bindings.find(a_quest); b != bindings.end()) {
			for (auto& [alias, scripts] : b->second.aliasScripts) {
				a_vm.SendEvent({ a_quest, alias }, "OnInit");
			}
		}
		return true;
	}

	bool Model::SetStage(Vm& a_vm, std::uint32_t a_quest, std::int32_t a_stage)
	{
		auto& qs = quests[a_quest];
		if (!qs.running) {
			Start(a_vm, a_quest);
		}
		if (qs.done.count(a_stage)) {
			return false;  // the engine doesn't re-run a stage that's already done
		}
		qs.stage = a_stage;
		qs.done.insert(a_stage);
		Event("stage " + Name(a_quest) + " " + std::to_string(a_stage));
		if (auto b = bindings.find(a_quest); runFragments && b != bindings.end()) {
			const auto frags = b->second.fragments;  // copy: fragments may set further stages
			for (const auto& f : frags) {
				if (f.stage == a_stage) {
					a_vm.Call({ a_quest, -1 }, f.script, f.function);
				}
			}
		}
		return true;
	}

	void Model::Tick(Vm& a_vm, double a_now)
	{
		for (std::size_t k = 0; k < timers.size();) {
			if (timers[k].due > a_now) {
				++k;
				continue;
			}
			const Timer t = timers[k];
			if (t.interval > 0.0) {
				timers[k].due = a_now + t.interval;
				++k;
			} else {
				timers.erase(timers.begin() + static_cast<std::ptrdiff_t>(k));
			}
			a_vm.Call(t.h, t.script, t.event);
		}
	}

	void Model::BindNatives(Vm& a_vm)
	{
		_vm = &a_vm;
		auto& vm = a_vm;

		// An engine-side effect: a command for the game simulating that actor/object, with its arguments.
		auto command = [this](std::string a_name) {
			return [this, n = std::move(a_name)](NativeCall& c) {
				std::string e = "cmd " + n + " " + Hex(Self(c));
				for (const auto& a : c.args) e += " " + a.ToString();
				Event(std::move(e));
				return NativeResult{};
			};
		};

		// ---- Quest: authoritative state lives here ----
		vm.Bind("Quest.SetStage", [this, &vm](NativeCall& c) { return NativeResult{ Value::Bool(SetStage(vm, Self(c), ArgI(c, 0))) }; });
		vm.Bind("Quest.SetCurrentStageID", [this, &vm](NativeCall& c) { return NativeResult{ Value::Bool(SetStage(vm, Self(c), ArgI(c, 0))) }; });
		vm.Bind("Quest.SetActive", [this](NativeCall& c) {
			Event("active " + Name(Self(c)) + (ArgB(c, 0, true) ? " on" : " off"));
			return NativeResult{};
		});
		vm.Bind("Quest.GetStage", [this](NativeCall& c) { return NativeResult{ Value::Int(quests[Self(c)].stage) }; });
		vm.Bind("Quest.GetCurrentStageID", [this](NativeCall& c) { return NativeResult{ Value::Int(quests[Self(c)].stage) }; });
		vm.Bind("Quest.GetStageDone", [this](NativeCall& c) { return NativeResult{ Value::Bool(quests[Self(c)].done.count(ArgI(c, 0)) > 0) }; });
		vm.Bind("Quest.IsStageDone", [this](NativeCall& c) { return NativeResult{ Value::Bool(quests[Self(c)].done.count(ArgI(c, 0)) > 0) }; });
		vm.Bind("Quest.IsRunning", [this](NativeCall& c) { return NativeResult{ Value::Bool(quests[Self(c)].running) }; });
		vm.Bind("Quest.IsActive", [this](NativeCall& c) { return NativeResult{ Value::Bool(quests[Self(c)].running) }; });
		vm.Bind("Quest.IsCompleted", [this](NativeCall& c) { return NativeResult{ Value::Bool(quests[Self(c)].completed) }; });
		vm.Bind("Quest.IsStopped", [this](NativeCall& c) { return NativeResult{ Value::Bool(!quests[Self(c)].running) }; });
		vm.Bind("Quest.IsStopping", [](NativeCall&) { return NativeResult{ Value::Bool(false) }; });
		vm.Bind("Quest.IsStarting", [](NativeCall&) { return NativeResult{ Value::Bool(false) }; });
		vm.Bind("Quest.Start", [this, &vm](NativeCall& c) { return NativeResult{ Value::Bool(Start(vm, Self(c))) }; });
		vm.Bind("Quest.Stop", [this](NativeCall& c) {
			quests[Self(c)].running = false;
			Event("stop " + Name(Self(c)));
			return NativeResult{};
		});
		vm.Bind("Quest.Reset", [this](NativeCall& c) {
			quests[Self(c)] = {};
			Event("reset " + Name(Self(c)));
			return NativeResult{};
		});
		vm.Bind("Quest.CompleteQuest", [this](NativeCall& c) {
			quests[Self(c)].completed = true;
			Event("complete " + Name(Self(c)));
			return NativeResult{};
		});
		auto objective = [this](const char* a_state) {
			return [this, a_state](NativeCall& c) {
				const auto i = ArgI(c, 0);
				if (ArgB(c, 1, true)) {
					quests[Self(c)].objectives[i] = a_state;
					Event(std::string("objective ") + Name(Self(c)) + " " + std::to_string(i) + " " + a_state);
				}
				return NativeResult{};
			};
		};
		vm.Bind("Quest.SetObjectiveDisplayed", objective("displayed"));
		vm.Bind("Quest.SetObjectiveCompleted", objective("completed"));
		vm.Bind("Quest.SetObjectiveFailed", objective("failed"));
		auto isObjective = [this](const char* a_state) {
			return [this, a_state](NativeCall& c) {
				auto& o = quests[Self(c)].objectives;
				auto  it = o.find(ArgI(c, 0));
				return NativeResult{ Value::Bool(it != o.end() && (it->second == a_state || (std::string(a_state) == "displayed"))) };
			};
		};
		vm.Bind("Quest.IsObjectiveDisplayed", isObjective("displayed"));
		vm.Bind("Quest.IsObjectiveCompleted", isObjective("completed"));
		vm.Bind("Quest.IsObjectiveFailed", isObjective("failed"));
		vm.Bind("Quest.CompleteAllObjectives", [this](NativeCall& c) {
			for (auto& [i, s] : quests[Self(c)].objectives) if (s == "displayed") s = "completed";
			Event("objectives " + Name(Self(c)) + " all completed");
			return NativeResult{};
		});
		vm.Bind("Quest.FailAllObjectives", [this](NativeCall& c) {
			for (auto& [i, s] : quests[Self(c)].objectives) if (s == "displayed") s = "failed";
			Event("objectives " + Name(Self(c)) + " all failed");
			return NativeResult{};
		});
		vm.Bind("Quest.GetAlias", [](NativeCall& c) { return NativeResult{ Value::Obj({ Self(c), ArgI(c, 0) }, "alias") }; });
		// ModObjectiveGlobal(float mod, GlobalVariable global, int objective = -1, float target = -1,
		//                    bool countingUp = true, bool completeObjective = true, bool redisplay = true)
		vm.Bind("Quest.ModObjectiveGlobal", [this](NativeCall& c) {
			const auto g = ArgRef(c, 1);
			globals[g] += ArgF(c, 0);
			const auto obj = ArgI(c, 2, -1);
			const auto target = ArgF(c, 3, -1.0f);
			const bool reached = target >= 0.0f && (ArgB(c, 4, true) ? globals[g] >= target : globals[g] <= target);
			if (reached && obj >= 0 && ArgB(c, 5, true)) {
				quests[Self(c)].objectives[obj] = "completed";
				Event("objective " + Name(Self(c)) + " " + std::to_string(obj) + " completed");
			}
			return NativeResult{ Value::Bool(reached) };
		});
		vm.Bind("Quest.UpdateCurrentInstanceGlobal", [](NativeCall&) { return NativeResult{ Value::Bool(true) }; });

		// ---- Aliases ----
		vm.Bind("Alias.GetOwningQuest", [](NativeCall& c) { return NativeResult{ Value::Obj({ Self(c), -1 }, "quest") }; });
		vm.Bind("Alias.GetID", [](NativeCall& c) { return NativeResult{ Value::Int(c.self.h.alias) }; });
		auto getRef = [this](const char* a_type) {
			return [this, a_type](NativeCall& c) {
				const auto r = Fill(Self(c), c.self.h.alias);
				return NativeResult{ r ? Value::Obj({ r, -1 }, a_type) : Value::None() };
			};
		};
		vm.Bind("ReferenceAlias.GetReference", getRef("objectreference"));
		vm.Bind("ReferenceAlias.GetRef", getRef("objectreference"));
		vm.Bind("ReferenceAlias.GetActorReference", getRef("actor"));
		vm.Bind("ReferenceAlias.GetActorRef", getRef("actor"));
		vm.Bind("LocationAlias.GetLocation", getRef("location"));
		vm.Bind("ReferenceAlias.ForceRefTo", [this](NativeCall& c) {
			quests[Self(c)].fills[c.self.h.alias] = ArgRef(c, 0);
			Event("alias " + Name(Self(c)) + " " + std::to_string(c.self.h.alias) + " = " + Hex(ArgRef(c, 0)));
			return NativeResult{};
		});
		vm.Bind("LocationAlias.ForceLocationTo", [this](NativeCall& c) {
			quests[Self(c)].fills[c.self.h.alias] = ArgRef(c, 0);
			return NativeResult{};
		});
		auto clear = [this](NativeCall& c) {
			quests[Self(c)].fills.erase(c.self.h.alias);
			return NativeResult{};
		};
		vm.Bind("ReferenceAlias.Clear", clear);
		vm.Bind("LocationAlias.Clear", clear);
		vm.Bind("ReferenceAlias.TryToClear", clear);

		// ---- Game / Utility / Debug ----
		vm.Bind("Game.GetPlayer", [](NativeCall&) { return NativeResult{ Value::Obj({ kPlayerRef, -1 }, "actor") }; });
		vm.Bind("Game.GetForm", [](NativeCall& c) { return NativeResult{ c.args.empty() ? Value() : Value::Obj({ static_cast<std::uint32_t>(ArgI(c, 0)), -1 }, "form") }; });
		vm.Bind("Utility.Wait", [](NativeCall& c) { return NativeResult{ {}, ArgF(c, 0) }; });
		vm.Bind("Utility.WaitMenuMode", [](NativeCall& c) { return NativeResult{ {}, ArgF(c, 0) }; });
		vm.Bind("Utility.WaitGameTime", [](NativeCall& c) { return NativeResult{ {}, ArgF(c, 0) * 3600.0f / 20.0f }; });  // timescale 20
		vm.Bind("Utility.RandomInt", [](NativeCall& c) {
			static std::mt19937 rng(7);
			const auto lo = ArgI(c, 0), hi = ArgI(c, 1, 100);
			return NativeResult{ Value::Int(hi > lo ? std::uniform_int_distribution<std::int32_t>(lo, hi)(rng) : lo) };
		});
		vm.Bind("Utility.RandomFloat", [](NativeCall& c) {
			static std::mt19937 rng(7);
			const auto lo = ArgF(c, 0), hi = ArgF(c, 1, 1.0f);
			return NativeResult{ Value::Float(hi > lo ? std::uniform_real_distribution<float>(lo, hi)(rng) : lo) };
		});
		vm.Bind("Utility.GetCurrentGameTime", [&vm](NativeCall&) { return NativeResult{ Value::Float(static_cast<float>(vm.Now() * 20.0 / 86400.0)) }; });
		vm.Bind("Utility.GetCurrentRealTime", [&vm](NativeCall&) { return NativeResult{ Value::Float(static_cast<float>(vm.Now())) }; });
		vm.Bind("Utility.IsInMenuMode", [](NativeCall&) { return NativeResult{ Value::Bool(false) }; });
		vm.Bind("Debug.Trace", [](NativeCall&) { return NativeResult{}; });
		vm.Bind("Debug.TraceAndBox", [](NativeCall&) { return NativeResult{}; });
		vm.Bind("Debug.Notification", [this](NativeCall& c) {
			Event("notify " + (c.args.empty() ? std::string() : c.args[0].ToString()));
			return NativeResult{};
		});
		vm.Bind("Debug.MessageBox", [this](NativeCall& c) {
			Event("messagebox " + (c.args.empty() ? std::string() : c.args[0].ToString()));
			return NativeResult{};
		});

		// ---- Globals ----
		vm.Bind("GlobalVariable.GetValue", [this](NativeCall& c) { return NativeResult{ Value::Float(globals[Self(c)]) }; });
		vm.Bind("GlobalVariable.GetValueInt", [this](NativeCall& c) { return NativeResult{ Value::Int(static_cast<std::int32_t>(globals[Self(c)])) }; });
		vm.Bind("GlobalVariable.SetValue", [this](NativeCall& c) { globals[Self(c)] = ArgF(c, 0); return NativeResult{}; });
		vm.Bind("GlobalVariable.SetValueInt", [this](NativeCall& c) { globals[Self(c)] = static_cast<float>(ArgI(c, 0)); return NativeResult{}; });
		vm.Bind("GlobalVariable.Mod", [this](NativeCall& c) {
			globals[Self(c)] += ArgF(c, 0);
			return NativeResult{ Value::Float(globals[Self(c)]) };
		});

		// ---- References: state the server owns ----
		auto enable = [this](bool a_on) {
			return [this, a_on](NativeCall& c) {
				refs[Self(c)].enabled = a_on;
				Event(std::string(a_on ? "enable " : "disable ") + Hex(Self(c)));
				return NativeResult{};
			};
		};
		vm.Bind("ObjectReference.Enable", enable(true));
		vm.Bind("ObjectReference.EnableNoWait", enable(true));
		vm.Bind("ObjectReference.Disable", enable(false));
		vm.Bind("ObjectReference.DisableNoWait", enable(false));
		vm.Bind("ObjectReference.IsDisabled", [this](NativeCall& c) { return NativeResult{ Value::Bool(!refs[Self(c)].enabled) }; });
		vm.Bind("ObjectReference.IsEnabled", [this](NativeCall& c) { return NativeResult{ Value::Bool(refs[Self(c)].enabled) }; });
		vm.Bind("ObjectReference.AddItem", [this](NativeCall& c) {
			const auto n = ArgI(c, 1, 1);
			refs[Self(c)].items[ArgRef(c, 0)] += n;
			Event("additem " + Hex(Self(c)) + " " + Hex(ArgRef(c, 0)) + " x" + std::to_string(n));
			return NativeResult{};
		});
		vm.Bind("ObjectReference.RemoveItem", [this](NativeCall& c) {
			const auto n = ArgI(c, 1, 1);
			auto&      have = refs[Self(c)].items[ArgRef(c, 0)];
			const auto moved = std::min(have, n);
			have -= moved;
			if (const auto to = ArgRef(c, 3)) refs[to].items[ArgRef(c, 0)] += moved;
			Event("removeitem " + Hex(Self(c)) + " " + Hex(ArgRef(c, 0)) + " x" + std::to_string(n));
			return NativeResult{};
		});
		vm.Bind("ObjectReference.RemoveAllItems", [this](NativeCall& c) {
			auto& from = refs[Self(c)].items;
			if (const auto to = ArgRef(c, 0)) for (auto& [i, n] : from) refs[to].items[i] += n;
			from.clear();
			Event("removeallitems " + Hex(Self(c)));
			return NativeResult{};
		});
		vm.Bind("ObjectReference.GetItemCount", [this](NativeCall& c) { return NativeResult{ Value::Int(refs[Self(c)].items[ArgRef(c, 0)]) }; });
		vm.Bind("ObjectReference.Lock", [this](NativeCall& c) { refs[Self(c)].locked = ArgB(c, 0, true); return NativeResult{}; });
		vm.Bind("ObjectReference.IsLocked", [this](NativeCall& c) { return NativeResult{ Value::Bool(refs[Self(c)].locked) }; });
		vm.Bind("ObjectReference.PlaceAtMe", [this](NativeCall& c) {
			const auto r = _nextRef++;
			_created[r] = { ArgRef(c, 0), Self(c) };
			refs[r].enabled = !ArgB(c, 3, false);
			Event("placeatme " + Hex(ArgRef(c, 0)) + " at " + Hex(Self(c)) + " -> " + Hex(r));
			return NativeResult{ Value::Obj({ r, -1 }, ClassOf(r)) };
		});
		vm.Bind("ObjectReference.Delete", [this](NativeCall& c) { refs.erase(Self(c)); return NativeResult{}; });
		vm.Bind("ObjectReference.GetDistance", [](NativeCall&) { return NativeResult{ Value::Float(0.0f) }; });
		vm.Bind("ObjectReference.Is3DLoaded", [](NativeCall&) { return NativeResult{ Value::Bool(true) }; });
		vm.Bind("Form.GetFormID", [](NativeCall& c) { return NativeResult{ Value::Int(static_cast<std::int32_t>(Self(c))) }; });

		// ---- Actors: state the server owns ----
		vm.Bind("Actor.IsDead", [this](NativeCall& c) { return NativeResult{ Value::Bool(refs[Self(c)].dead) }; });
		vm.Bind("Actor.Kill", [this](NativeCall& c) {
			refs[Self(c)].dead = true;
			Event("kill " + Hex(Self(c)));
			return NativeResult{};
		});
		vm.Bind("Actor.KillEssential", [this](NativeCall& c) { refs[Self(c)].dead = true; Event("kill " + Hex(Self(c))); return NativeResult{}; });
		vm.Bind("Actor.Resurrect", [this](NativeCall& c) { refs[Self(c)].dead = false; Event("resurrect " + Hex(Self(c))); return NativeResult{}; });
		vm.Bind("Actor.AddToFaction", [this](NativeCall& c) { refs[Self(c)].factions[ArgRef(c, 0)] = 0; return NativeResult{}; });
		vm.Bind("Actor.RemoveFromFaction", [this](NativeCall& c) { refs[Self(c)].factions.erase(ArgRef(c, 0)); return NativeResult{}; });
		vm.Bind("Actor.SetFactionRank", [this](NativeCall& c) { refs[Self(c)].factions[ArgRef(c, 0)] = ArgI(c, 1); return NativeResult{}; });
		vm.Bind("Actor.GetFactionRank", [this](NativeCall& c) {
			auto& f = refs[Self(c)].factions;
			auto  it = f.find(ArgRef(c, 0));
			return NativeResult{ Value::Int(it == f.end() ? -2 : it->second) };
		});
		vm.Bind("Actor.IsInFaction", [this](NativeCall& c) { return NativeResult{ Value::Bool(refs[Self(c)].factions.count(ArgRef(c, 0)) > 0) }; });

		// ---- Update timers (Form, Alias and ActiveMagicEffect all have them) ----
		auto timer = [this](const char* a_event, bool a_repeat, float a_scale) {
			return [this, a_event, a_repeat, a_scale](NativeCall& c) {
				const double secs = std::max(0.0f, ArgF(c, 0)) * a_scale;
				const auto   script = c.self.type;
				std::erase_if(timers, [&](const Timer& t) { return t.h == c.self.h && t.script == script && t.event == a_event; });
				timers.push_back({ c.self.h, script, a_event, _vm->Now() + secs, a_repeat ? std::max(secs, 0.1) : 0.0 });
				return NativeResult{};
			};
		};
		auto untimer = [this](const char* a_event) {
			return [this, a_event](NativeCall& c) {
				std::erase_if(timers, [&](const Timer& t) { return t.h == c.self.h && t.script == c.self.type && t.event == a_event; });
				return NativeResult{};
			};
		};
		constexpr float kGameHour = 3600.0f / 20.0f;  // timescale 20
		for (const char* cls : { "Form", "Alias", "ActiveMagicEffect" }) {
			const std::string p = cls;
			vm.Bind(p + ".RegisterForUpdate", timer("OnUpdate", true, 1.0f));
			vm.Bind(p + ".RegisterForSingleUpdate", timer("OnUpdate", false, 1.0f));
			vm.Bind(p + ".RegisterForUpdateGameTime", timer("OnUpdateGameTime", true, kGameHour));
			vm.Bind(p + ".RegisterForSingleUpdateGameTime", timer("OnUpdateGameTime", false, kGameHour));
			vm.Bind(p + ".UnregisterForUpdate", untimer("OnUpdate"));
			vm.Bind(p + ".UnregisterForUpdateGameTime", untimer("OnUpdateGameTime"));
		}

		// ---- Actor values, relationships, essential flags: state the server owns ----
		auto avName = [](const NativeCall& c) { return c.args.empty() ? std::string() : Lower(c.args[0].ToString()); };
		auto avGet = [this, avName](NativeCall& c) {
			auto& av = refs[Self(c)].av;
			auto  it = av.find(avName(c));
			const auto n = avName(c);
			const float base = (n == "health" || n == "magicka" || n == "stamina") ? 100.0f : 0.0f;
			return NativeResult{ Value::Float(it != av.end() ? it->second : base) };
		};
		auto avSet = [this, avName](bool a_add, float a_sign) {
			return [this, avName, a_add, a_sign](NativeCall& c) {
				auto& v = refs[Self(c)].av[avName(c)];
				v = a_add ? v + a_sign * ArgF(c, 1) : ArgF(c, 1);
				return NativeResult{};
			};
		};
		for (const char* n : { "Actor.GetAV", "Actor.GetActorValue", "Actor.GetBaseAV", "Actor.GetBaseActorValue" }) vm.Bind(n, avGet);
		vm.Bind("Actor.GetActorValuePercentage", [](NativeCall&) { return NativeResult{ Value::Float(1.0f) }; });
		vm.Bind("Actor.GetAVPercentage", [](NativeCall&) { return NativeResult{ Value::Float(1.0f) }; });
		for (const char* n : { "Actor.SetAV", "Actor.SetActorValue", "Actor.ForceAV", "Actor.ForceActorValue" }) vm.Bind(n, avSet(false, 1.0f));
		for (const char* n : { "Actor.ModAV", "Actor.ModActorValue", "Actor.RestoreAV", "Actor.RestoreActorValue" }) vm.Bind(n, avSet(true, 1.0f));
		for (const char* n : { "Actor.DamageAV", "Actor.DamageActorValue" }) vm.Bind(n, avSet(true, -1.0f));
		vm.Bind("Actor.SetRelationshipRank", [this](NativeCall& c) { refs[Self(c)].relationships[ArgRef(c, 0)] = ArgI(c, 1); return NativeResult{}; });
		vm.Bind("Actor.GetRelationshipRank", [this](NativeCall& c) { return NativeResult{ Value::Int(RelationshipRank(Self(c), ArgRef(c, 0))) }; });
		// Essential/protected/invulnerable feed the Story Guardian (shared-story.md).
		auto flag = [this](std::optional<bool> RefState::* a_f, const char* a_what) {
			return [this, a_f, a_what](NativeCall& c) {
				refs[Self(c)].*a_f = ArgB(c, 0, true);
				Event(std::string(a_what) + " " + Hex(Self(c)) + (ArgB(c, 0, true) ? " on" : " off"));
				return NativeResult{};
			};
		};
		vm.Bind("ActorBase.SetEssential", flag(&RefState::essential, "essential"));
		vm.Bind("ActorBase.SetProtected", flag(&RefState::protectedFlag, "protected"));
		vm.Bind("ActorBase.SetInvulnerable", flag(&RefState::invulnerable, "invulnerable"));
		vm.Bind("ActorBase.IsEssential", [this](NativeCall& c) { return NativeResult{ Value::Bool(ActorFlag(Self(c), 0x2, &RefState::essential)) }; });
		vm.Bind("ActorBase.IsProtected", [this](NativeCall& c) { return NativeResult{ Value::Bool(ActorFlag(Self(c), 0x800, &RefState::protectedFlag)) }; });

		// The Story Manager: how quests start other quests. SendStoryEvent(akLoc, akRef1, akRef2, aiValue1,
		// aiValue2) is a script event (SCPT) with the keyword as K1.
		auto storyEvent = [this, &vm](NativeCall& c) {  // -> whether it started a quest
			StoryEvent ev{ "SCPT", { { "K1", Self(c) } }, { { "V1", static_cast<float>(ArgI(c, 3)) }, { "V2", static_cast<float>(ArgI(c, 4)) } } };
			for (auto [k, member] : { std::pair<std::size_t, const char*>{ 0, "L1" }, { 1, "R1" }, { 2, "R2" } }) {
				if (const auto f = ArgRef(c, k)) ev.forms[member] = f;
			}
			storyEventsSent.push_back(ev);
			const auto started = SendStoryEvent(vm, ev);
			std::string e = "storyevent " + Hex(Self(c));
			for (auto& [member, form] : ev.forms) {
				if (member != "K1") e += " " + member + "=" + Hex(form);
			}
			for (auto q : started) e += " -> " + Name(q);
			Event(std::move(e));
			return !started.empty();
		};
		vm.Bind("Keyword.SendStoryEvent", [storyEvent](NativeCall& c) { storyEvent(c); return NativeResult{}; });
		vm.Bind("Keyword.SendStoryEventAndWait", [storyEvent](NativeCall& c) { return NativeResult{ Value::Bool(storyEvent(c)) }; });

		// ---- Client-side only (logging, input, UI filters, music): nothing for the server to do ----
		for (const char* name : { "Debug.OpenUserLog", "Debug.CloseUserLog", "Debug.TraceUser", "Debug.TraceStack",
				 "ReferenceAlias.AddInventoryEventFilter", "ReferenceAlias.RemoveInventoryEventFilter",
				 "ReferenceAlias.RemoveAllInventoryEventFilters", "ObjectReference.AddInventoryEventFilter",
				 "ObjectReference.RemoveAllInventoryEventFilters", "Form.RegisterForAnimationEvent",
				 "Form.UnregisterForAnimationEvent", "Form.RegisterForSleep", "Form.UnregisterForSleep",
				 "Form.RegisterForTrackedStatsEvent", "Form.UnregisterForTrackedStatsEvent", "Alias.RegisterForSleep",
				 "Alias.RegisterForAnimationEvent", "Alias.UnregisterForAnimationEvent", "Alias.RegisterForTrackedStatsEvent" }) {
			vm.Bind(name, [](NativeCall&) { return NativeResult{}; });
		}
		vm.Bind("Game.UsingGamepad", [](NativeCall&) { return NativeResult{ Value::Bool(false) }; });
		vm.Bind("Scene.IsPlaying", [](NativeCall&) { return NativeResult{ Value::Bool(false) }; });
		vm.Bind("Location.IsLoaded", [](NativeCall&) { return NativeResult{ Value::Bool(false) }; });

		// ---- Static world data (world_export.py): what the game would read from its records ----
		auto refOf = [this](std::uint32_t a_ref) -> const WorldData::Ref* {
			auto it = world.refs.find(a_ref);
			return it == world.refs.end() ? nullptr : &it->second;
		};
		auto obj = [this](std::uint32_t a_form, const char* a_fallback) {
			if (!a_form) return Value::None();
			const auto cls = ClassOf(a_form);
			return Value::Obj({ a_form, -1 }, cls.empty() ? a_fallback : cls);
		};
		// A placed reference's base object; the player's is the Player NPC (until the server tracks each
		// player's own race and looks, the plugin's defaults stand in).
		auto baseOf = [this, refOf](std::uint32_t a_ref) { return a_ref == kPlayerRef || refOf(a_ref) || _created.count(a_ref) ? BaseOf(a_ref) : 0; };
		vm.Bind("ObjectReference.GetBaseObject", [baseOf, obj](NativeCall& c) { return NativeResult{ obj(baseOf(Self(c)), "Form") }; });
		vm.Bind("Actor.GetActorBase", [baseOf, obj](NativeCall& c) { return NativeResult{ obj(baseOf(Self(c)), "ActorBase") }; });
		vm.Bind("Actor.GetLeveledActorBase", [baseOf, obj](NativeCall& c) { return NativeResult{ obj(baseOf(Self(c)), "ActorBase") }; });
		vm.Bind("ObjectReference.GetParentCell", [this, refOf, obj](NativeCall& c) {
			auto* r = refOf(PlacedAt(Self(c)));
			return NativeResult{ obj(r ? r->cell : 0, "Cell") };
		});
		auto location = [this, obj](NativeCall& c) { return NativeResult{ obj(EditorLocation(Self(c)), "Location") }; };
		vm.Bind("ObjectReference.GetCurrentLocation", location);
		vm.Bind("ObjectReference.GetEditorLocation", location);
		vm.Bind("ObjectReference.GetWorldSpace", [this, refOf, obj](NativeCall& c) {
			auto* r = refOf(PlacedAt(Self(c)));
			auto  cell = r ? world.cells.find(r->cell) : world.cells.end();
			return NativeResult{ obj(cell != world.cells.end() ? cell->second.world : 0, "WorldSpace") };
		});
		vm.Bind("ObjectReference.GetLinkedRef", [refOf, obj](NativeCall& c) {
			const auto kw = ArgRef(c, 0);
			if (auto* r = refOf(Self(c))) {
				for (auto& [k, target] : r->links) {
					if (k == kw) return NativeResult{ obj(target, "ObjectReference") };
				}
			}
			return NativeResult{};
		});
		vm.Bind("Form.HasKeyword", [this, refOf](NativeCall& c) {
			const auto kw = ArgRef(c, 0);
			auto       has = [&](std::uint32_t f) {
                auto it = world.keywords.find(f);
                return it != world.keywords.end() && std::find(it->second.begin(), it->second.end(), kw) != it->second.end();
			};
			const auto base = BaseOf(Self(c));  // a reference has its base object's keywords
			return NativeResult{ Value::Bool(has(Self(c)) || (base != Self(c) && has(base))) };
		});
		vm.Bind("Location.HasKeyword", [this](NativeCall& c) {
			auto it = world.keywords.find(Self(c));
			return NativeResult{ Value::Bool(it != world.keywords.end() && std::find(it->second.begin(), it->second.end(), ArgRef(c, 0)) != it->second.end()) };
		});
		vm.Bind("Location.GetKeywordData", [this](NativeCall& c) {
			auto it = _keywordData.find({ Self(c), ArgRef(c, 0) });
			return NativeResult{ Value::Float(it == _keywordData.end() ? 0.0f : static_cast<float>(it->second)) };
		});
		vm.Bind("Location.SetKeywordData", [this](NativeCall& c) {
			_keywordData[{ Self(c), ArgRef(c, 0) }] = static_cast<std::int32_t>(ArgF(c, 1));
			return NativeResult{};
		});
		vm.Bind("FormList.GetSize", [this](NativeCall& c) { return NativeResult{ Value::Int(static_cast<std::int32_t>(world.lists[Self(c)].size())) }; });
		vm.Bind("FormList.GetAt", [this, obj](NativeCall& c) {
			auto&      l = world.lists[Self(c)];
			const auto i = ArgI(c, 0);
			return NativeResult{ i >= 0 && i < static_cast<std::int32_t>(l.size()) ? obj(l[i], "Form") : Value::None() };
		});
		vm.Bind("FormList.HasForm", [this](NativeCall& c) {
			auto& l = world.lists[Self(c)];
			return NativeResult{ Value::Bool(std::find(l.begin(), l.end(), ArgRef(c, 0)) != l.end()) };
		});
		vm.Bind("FormList.Find", [this](NativeCall& c) {
			auto& l = world.lists[Self(c)];
			auto  it = std::find(l.begin(), l.end(), ArgRef(c, 0));
			return NativeResult{ Value::Int(it == l.end() ? -1 : static_cast<std::int32_t>(it - l.begin())) };
		});
		vm.Bind("FormList.AddForm", [this](NativeCall& c) { world.lists[Self(c)].push_back(ArgRef(c, 0)); return NativeResult{}; });
		vm.Bind("FormList.RemoveAddedForm", [this](NativeCall& c) {
			auto& l = world.lists[Self(c)];
			l.erase(std::remove(l.begin(), l.end(), ArgRef(c, 0)), l.end());
			return NativeResult{};
		});
		auto npcOf = [this](std::uint32_t a_ref) -> const WorldData::Npc* {
			auto it = world.npcs.find(BaseOf(a_ref));
			return it == world.npcs.end() ? nullptr : &it->second;
		};
		vm.Bind("Actor.GetLevel", [npcOf](NativeCall& c) {
			auto* n = npcOf(Self(c));
			return NativeResult{ Value::Int(n ? std::max(1, n->level) : 1) };
		});
		vm.Bind("Actor.GetRace", [this, obj](NativeCall& c) {
			auto* t = Traits(BaseOf(Self(c)));
			return NativeResult{ obj(t ? t->race : 0, "Race") };
		});
		vm.Bind("Actor.GetCrimeFaction", [npcOf, obj](NativeCall& c) {
			auto* n = npcOf(Self(c));
			return NativeResult{ obj(n ? n->crimeFaction : 0, "Faction") };
		});
		auto pos = [this, refOf](int a_axis, bool a_angle) {
			return [this, refOf, a_axis, a_angle](NativeCall& c) {
				auto* r = refOf(PlacedAt(Self(c)));
				return NativeResult{ Value::Float(r ? (a_angle ? r->rot[a_axis] * 57.29578f : r->pos[a_axis]) : 0.0f) };
			};
		};
		vm.Bind("ObjectReference.GetPositionX", pos(0, false));
		vm.Bind("ObjectReference.GetPositionY", pos(1, false));
		vm.Bind("ObjectReference.GetPositionZ", pos(2, false));
		vm.Bind("ObjectReference.GetAngleX", pos(0, true));
		vm.Bind("ObjectReference.GetAngleY", pos(1, true));
		vm.Bind("ObjectReference.GetAngleZ", pos(2, true));
		vm.Bind("ActorBase.IsUnique", [this](NativeCall& c) {
			auto it = world.npcs.find(Self(c));
			return NativeResult{ Value::Bool(it != world.npcs.end() && (it->second.flags & 0x20)) };
		});
		vm.Bind("ActorBase.GetDeadCount", [this](NativeCall& c) {
			std::int32_t n = 0;
			for (auto& [ref, st] : refs) {
				if (st.dead) {
					auto r = world.refs.find(ref);
					n += r != world.refs.end() && r->second.base == Self(c);
				}
			}
			return NativeResult{ Value::Int(n) };
		});
		vm.Bind("Cell.IsInterior", [this](NativeCall& c) {
			auto it = world.cells.find(Self(c));
			return NativeResult{ Value::Bool(it != world.cells.end() && it->second.interior) };
		});
		vm.Bind("Cell.IsAttached", [](NativeCall&) { return NativeResult{ Value::Bool(false) }; });  // no game has it loaded server-side
		vm.Bind("Location.IsChild", [this](NativeCall& c) {  // is akOther a child of this location?
			std::uint32_t l = ArgRef(c, 0);
			for (int depth = 0; depth < 16 && l; ++depth) {
				auto it = world.parentLocation.find(l);
				l = it == world.parentLocation.end() ? 0 : it->second;
				if (l == Self(c)) return NativeResult{ Value::Bool(true) };
			}
			return NativeResult{ Value::Bool(false) };
		});
		vm.Bind("Location.SetCleared", [this](NativeCall& c) {
			refs[Self(c)].cleared = ArgB(c, 0, true);
			Event("cleared " + Hex(Self(c)));
			return NativeResult{};
		});
		vm.Bind("Location.IsCleared", [this](NativeCall& c) { return NativeResult{ Value::Bool(refs[Self(c)].cleared) }; });
		vm.Bind("Actor.ModFactionRank", [this](NativeCall& c) { refs[Self(c)].factions[ArgRef(c, 0)] += ArgI(c, 1); return NativeResult{}; });
		vm.Bind("Game.IsWordUnlocked", [this](NativeCall& c) { return NativeResult{ Value::Bool(_wordsUnlocked.count(ArgRef(c, 0)) > 0) }; });
		for (const char* n : { "Game.UnlockWord", "Game.TeachWord" }) {
			vm.Bind(n, [this, n](NativeCall& c) {
				_wordsUnlocked.insert(ArgRef(c, 0));
				Event(std::string(n) + " " + Hex(ArgRef(c, 0)));  // in co-op: the whole party learns it
				return NativeResult{};
			});
		}
		vm.Bind("ObjectReference.PlaceActorAtMe", [this](NativeCall& c) {
			const auto r = _nextRef++;
			_created[r] = { ArgRef(c, 0), Self(c) };
			Event("placeactoratme " + Hex(ArgRef(c, 0)) + " at " + Hex(Self(c)) + " -> " + Hex(r));
			return NativeResult{ Value::Obj({ r, -1 }, "actor") };
		});
		vm.Bind("FormList.Revert", [this](NativeCall& c) { world.lists[Self(c)].clear(); return NativeResult{}; });
		// Questions only a loaded game can answer; server-side the answer is "not right now".
		for (const char* n : { "Actor.IsOnMount", "Actor.IsBeingRidden", "Actor.IsAllowedToFly", "ObjectReference.IsInDialogueWithPlayer",
				 "Actor.HasLOS", "Actor.IsEquipped", "ObjectReference.GetAnimationVariableBool", "Actor.IsInCombat", "Actor.IsWeaponDrawn",
				 "Actor.IsSneaking", "Actor.IsDetectedBy", "ObjectReference.IsFurnitureInUse", "Actor.IsSwimming", "Actor.IsSprinting",
				 "Actor.IsBleedingOut" }) {
			vm.Bind(n, [](NativeCall&) { return NativeResult{ Value::Bool(false) }; });
		}
		for (const char* n : { "Actor.GetEquippedSpell", "Actor.GetCombatTarget", "ObjectReference.GetKey", "Weather.FindWeather",
				 "Weather.GetCurrentWeather", "Actor.GetEquippedWeapon", "Actor.GetEquippedShield", "Actor.GetEquippedShout",
				 "Actor.GetSitState" }) {
			vm.Bind(n, [](NativeCall&) { return NativeResult{}; });
		}
		vm.Bind("Math.abs", [](NativeCall& c) { return NativeResult{ Value::Float(std::fabs(ArgF(c, 0))) }; });
		vm.Bind("Math.Floor", [](NativeCall& c) { return NativeResult{ Value::Int(static_cast<std::int32_t>(std::floor(ArgF(c, 0)))) }; });
		vm.Bind("Math.Ceiling", [](NativeCall& c) { return NativeResult{ Value::Int(static_cast<std::int32_t>(std::ceil(ArgF(c, 0)))) }; });
		vm.Bind("Math.sqrt", [](NativeCall& c) { return NativeResult{ Value::Float(std::sqrt(ArgF(c, 0))) }; });
		vm.Bind("Math.pow", [](NativeCall& c) { return NativeResult{ Value::Float(std::pow(ArgF(c, 0), ArgF(c, 1))) }; });

		// ---- Engine-side effects: commands for the game simulating that actor/object ----
		for (const char* name : { "Actor.EvaluatePackage", "Actor.StartCombat", "Actor.StopCombat", "Actor.StopCombatAlarm", "Actor.SetGhost",
				 "Actor.SetRestrained", "Actor.SetDontMove", "Actor.SetAlert", "Actor.SetPlayerTeammate", "Actor.AllowPCDialogue",
				 "Actor.EquipItem", "Actor.UnequipItem", "Actor.SetOutfit", "Actor.AddSpell", "Actor.RemoveSpell",
				 "Actor.SendAssaultAlarm", "Actor.MoveToPackageLocation", "Actor.SetCrimeFaction", "Actor.SetUnconscious",
				 "Actor.SetNoBleedoutRecovery", "Actor.ResetHealthAndLimbs", "Actor.DrawWeapon", "Actor.SetExpressionOverride",
				 "Actor.ClearExpressionOverride", "Actor.SetLookAt", "Actor.ClearLookAt", "Actor.KeepOffsetFromActor",
				 "Actor.ClearKeepOffsetFromActor", "Actor.SendTrespassAlarm", "Actor.SetVehicle", "Actor.DispelAllSpells",
				 "ObjectReference.MoveTo", "ObjectReference.MoveToMyEditorLocation", "ObjectReference.AddToMap",
				 "ObjectReference.Activate", "ObjectReference.PlayAnimation", "ObjectReference.PlayAnimationAndWait",
				 "ObjectReference.Say", "ObjectReference.SetOpen", "ObjectReference.BlockActivation",
				 "ObjectReference.SetDestroyed", "ObjectReference.SetLockLevel", "ObjectReference.SetActorOwner",
				 "ObjectReference.SetFactionOwner", "ObjectReference.KnockAreaEffect", "ObjectReference.PushActorAway",
				 "ObjectReference.TranslateTo", "ObjectReference.StopTranslation", "ObjectReference.SetMotionType",
				 "ObjectReference.ApplyHavokImpulse", "ObjectReference.PlayGamebryoAnimation", "ObjectReference.SetAnimationVariableBool",
				 "ObjectReference.SetAnimationVariableFloat", "ObjectReference.SetAnimationVariableInt", "ObjectReference.CreateDetectionEvent",
				 "ObjectReference.InterruptCast", "ObjectReference.SetPosition", "ObjectReference.SetAngle", "ObjectReference.SetScale",
				 "ObjectReference.ForceAddRagdollToWorld", "ObjectReference.Reset", "ObjectReference.DamageObject",
				 "ObjectReference.SetNoFavorAllowed", "Scene.Start", "Scene.Stop", "Scene.ForceStart", "Faction.SetEnemy",
				 "Faction.SetAlly", "Faction.SetReaction", "Faction.SendAssaultAlarm", "Faction.SetPlayerEnemy",
				 "Faction.SetCrimeGold", "Faction.ModCrimeGold", "Faction.SetCrimeGoldViolent", "Faction.PlayerPayCrimeGold",
				 "Sound.Play", "Sound.PlayAndWait", "VisualEffect.Play", "VisualEffect.Stop", "EffectShader.Play", "EffectShader.Stop",
				 "ImageSpaceModifier.Apply", "ImageSpaceModifier.ApplyCrossFade", "ImageSpaceModifier.Remove", "ImageSpaceModifier.RemoveCrossFade",
				 "Weather.ForceActive", "Weather.SetActive", "Weather.ReleaseOverride", "Spell.Cast", "Spell.RemoteCast",
				 "Game.FadeOutGame", "Game.ShakeCamera", "Game.ShakeController", "Game.EnableFastTravel", "Game.DisablePlayerControls",
				 "Game.EnablePlayerControls", "Game.SetInChargen", "Game.AddAchievement", "Game.IncrementStat", "Game.QueryStat",
				 "Game.ForceThirdPerson", "Game.ForceFirstPerson", "Game.AddPerkPoints",
				 "Game.RequestAutoSave", "Game.SetPlayerAIDriven", "Game.TriggerScreenBlood", "Game.PlayBink",
				 "Game.SetHudCartMode", "Game.ShowFirstPersonGeometry", "Game.PrecacheCharGen", "Game.PrecacheCharGenClear",
				 "Game.SetCameraTarget", "Game.EnableFastTravel", "Game.SetAllowFlyingMountLandingRequests", "Game.ShowRaceMenu",
				 "Message.ResetHelpMessage", "Game.ForceFirstPerson", "Debug.SendAnimationEvent", "Actor.PathToReference",
				 "Actor.SetForcedLandingMarker", "Actor.OpenInventory", "Actor.ShowBarterMenu", "Actor.SetHeadTracking",
				 "Actor.UnequipAll", "Actor.RemoveFromAllFactions", "Actor.StartSneaking", "Actor.SetAttackActorOnSight",
				 "Actor.SetIntimidated", "Actor.ModFavorPoints", "Actor.StartCannibal", "Actor.StartVampireFeed",
				 "Actor.SetBribed", "Actor.EnableAI", "Actor.SetCriticalStage", "Actor.MoveToWhenUnloaded", "Actor.SetAlpha",
				 "Actor.PlayIdle", "Actor.PlayIdleWithTarget", "Actor.AddPerk", "Actor.RemovePerk", "ObjectReference.IgnoreFriendlyHits",
				 "MusicType.Add", "MusicType.Remove", "Actor.SetAllowFlying", "Actor.SetRace", "Game.IncrementSkill",
				 "Game.IncrementSkillBy", "Actor.SetAllowFlyingEx", "Actor.SetHeadTracking", "Actor.StartDeferredKill",
				 "Actor.EndDeferredKill", "Actor.SetDoingFavor", "Actor.ShowGiftMenu", "Actor.UnLockOwnedDoorsInCell",
				 "Actor.SetNotShowOnStealthMeter", "Cell.Reset", "Cell.SetPublic", "Cell.SetFactionOwner", "Cell.SetActorOwner",
				 "Sound.StopInstance", "Message.ShowAsHelpMessage", "Actor.DispelSpell", "ImageSpaceModifier.PopTo",
				 "Actor.AllowBleedoutDialogue", "Game.SetBeastForm", "Actor.PlaySubGraphAnimation", "Game.SetPlayerReportCrime",
				 "Game.PlayerMoveToFacing", "Actor.EquipShout", "Actor.UnequipShout", "Game.PlayerAttachToActor",
				 "Game.FadeOutGameRemain", "LeveledItem.AddForm", "LeveledActor.AddForm", "Actor.EquipSpell", "Actor.UnequipSpell",
				 "Game.SetSittingRotation", "Game.ForceFirstPerson", "Actor.ClearArrested", "Actor.SetPlayerResistingArrest",
				 "Cell.SetFogPlanes", "Cell.SetFogColor", "Game.ClearTempEffects", "Game.PlayerDelayedMoveTo", "Game.PlayerFollowActor",
				 "Game.ClearPrison", "Game.HideTitleSequenceMenu", "Game.ShowTitleSequenceMenu", "Game.StartTitleSequence",
				 "Game.PlayerAllowUpdateHmd", "Game.PlayerQuickExitCart", "Game.RequestSave", "Game.SendWereWolfTransformation",
				 "Game.VRFadeOutGame", "ShaderParticleGeometry.Apply", "ShaderParticleGeometry.Remove", "Scene.SetPhase",
				 "Spell.Preload", "Actor.AttachAshPile", "Actor.DoCombatSpellApply", "Actor.SetSubGraphFloatVariable",
				 "Faction.SendPlayerToJail", "ObjectReference.ClearDestruction", "ObjectReference.TetherToHorse" }) {
			vm.Bind(name, command(name));
		}
		// Engine effects whose result the server also keeps: known spells and shouts, the map, ownership.
		for (const char* n : { "Actor.AddSpell", "Actor.AddShout", "Actor.RemoveSpell", "Actor.RemoveShout" }) {
			const bool add = std::string(n).find(".Add") != std::string::npos;
			vm.Bind(n, [this, add, cmd = command(n)](NativeCall& c) {
				auto& st = refs[Self(c)];
				(add ? st.spellsAdded : st.spellsRemoved).insert(ArgRef(c, 0));
				(add ? st.spellsRemoved : st.spellsAdded).erase(ArgRef(c, 0));
				auto r = cmd(c);
				if (add) r.ret = Value::Bool(true);  // AddSpell returns whether it was added
				return r;
			});
		}
		vm.Bind("ObjectReference.AddToMap", [this, cmd = command("ObjectReference.AddToMap")](NativeCall& c) {
			auto& st = refs[Self(c)];
			st.onMap = true;
			st.fastTravel = st.fastTravel || ArgB(c, 0, false);
			return cmd(c);
		});
		vm.Bind("ObjectReference.IsMapMarkerVisible", [this](NativeCall& c) { return NativeResult{ Value::Bool(refs[Self(c)].onMap) }; });
		vm.Bind("ObjectReference.CanFastTravelToMarker", [this](NativeCall& c) { return NativeResult{ Value::Bool(refs[Self(c)].fastTravel) }; });
		for (const char* n : { "ObjectReference.SetFactionOwner", "ObjectReference.SetActorOwner" }) {
			vm.Bind(n, [this, cmd = command(n)](NativeCall& c) {
				refs[Self(c)].owner = ArgRef(c, 0);
				return cmd(c);
			});
		}

		// Line of sight is the simulating game's to observe: record the watch, tell the game; it reports the
		// change and the server delivers OnGainLOS / OnLostLOS.
		for (const char* cls : { "Form", "Alias", "ActiveMagicEffect" }) {
			const std::string p = cls;
			auto watch = [this](bool a_gain, bool a_lost, bool a_single, std::string a_name) {
				return [this, a_gain, a_lost, a_single, n = std::move(a_name)](NativeCall& c) {
					losWatches.push_back({ c.self.h, c.self.type, ArgRef(c, 0), ArgRef(c, 1), a_gain, a_lost, a_single });
					Event("cmd " + n + " " + Hex(ArgRef(c, 0)) + " " + Hex(ArgRef(c, 1)));
					return NativeResult{};
				};
			};
			vm.Bind(p + ".RegisterForLOS", watch(true, true, false, "RegisterForLOS"));
			vm.Bind(p + ".RegisterForSingleLOSGain", watch(true, false, true, "RegisterForSingleLOSGain"));
			vm.Bind(p + ".RegisterForSingleLOSLost", watch(false, true, true, "RegisterForSingleLOSLost"));
			vm.Bind(p + ".UnregisterForLOS", [this](NativeCall& c) {
				std::erase_if(losWatches, [&](const LosWatch& w) { return w.h == c.self.h && w.viewer == ArgRef(c, 0) && w.target == ArgRef(c, 1); });
				Event("cmd UnregisterForLOS " + Hex(ArgRef(c, 0)) + " " + Hex(ArgRef(c, 1)));
				return NativeResult{};
			});
		}

		// ---- More static world data ----
		vm.Bind("ActorBase.GetRace", [this, obj](NativeCall& c) {
			const auto* t = Traits(Self(c));
			return NativeResult{ obj(t ? t->race : 0, "Race") };
		});
		vm.Bind("ActorBase.GetSex", [this](NativeCall& c) {  // 0 male, 1 female (-1: no record)
			const auto* t = Traits(Self(c));
			return NativeResult{ Value::Int(t ? static_cast<std::int32_t>(t->flags & 0x1) : -1) };
		});
		vm.Bind("ObjectReference.GetNthLinkedRef", [this, obj](NativeCall& c) {  // the chain of keyword-less links
			std::uint32_t ref = Self(c);
			for (std::int32_t k = 0; k < ArgI(c, 0) && ref; ++k) {
				auto r = world.refs.find(ref);
				ref = 0;
				if (r != world.refs.end()) {
					for (auto& [kw, target] : r->second.links) if (!kw) { ref = target; break; }
				}
			}
			return NativeResult{ obj(ref, "ObjectReference") };
		});
		auto aliveCount = [this](bool a_alive) {
			return [this, a_alive](NativeCall& c) {  // references in that role in this location (and its children)
				std::int32_t n = 0;
				for (auto [it, end] = _refsByRefType.equal_range(ArgRef(c, 0)); it != end; ++it) {
					if (!InLocation(EditorLocation(it->second), Self(c))) continue;
					auto st = refs.find(it->second);
					const bool dead = st != refs.end() && st->second.dead;
					n += dead != a_alive;
				}
				return NativeResult{ Value::Int(n) };
			};
		};
		vm.Bind("Location.GetRefTypeAliveCount", aliveCount(true));
		vm.Bind("Location.GetRefTypeDeadCount", aliveCount(false));
		vm.Bind("Game.GetFormFromFile", [this, obj](NativeCall& c) {  // a plugin-local id -> the runtime form (None if absent)
			static const std::vector<std::string> kDefaultOrder{ "Skyrim.esm", "Update.esm", "Dawnguard.esm", "HearthFires.esm", "Dragonborn.esm" };
			const auto& order = world.loadOrder.empty() ? kDefaultOrder : world.loadOrder;  // world_export.py's default order
			const auto  file = c.args.size() > 1 ? Lower(c.args[1].ToString()) : std::string();
			for (std::size_t i = 0; i < order.size(); ++i) {
				if (Lower(order[i]) != file) continue;
				const auto form = static_cast<std::uint32_t>(i << 24) | (static_cast<std::uint32_t>(ArgI(c, 0)) & 0xFFFFFF);
				return NativeResult{ world.types.count(form) ? obj(form, "Form") : Value::None() };
			}
			return NativeResult{};
		});
		// The server doesn't record thefts yet (games will report them); nothing stolen is the true state.
		vm.Bind("Faction.GetStolenItemValueNoCrime", [](NativeCall&) { return NativeResult{ Value::Int(0) }; });
		vm.Bind("Faction.GetStolenItemValueCrime", [](NativeCall&) { return NativeResult{ Value::Int(0) }; });

		// Natives that need data newer exports carry (world_export.py): bound only when it's there, so an
		// older export still counts them as unbound rather than answering from nothing.
		if (!world.relationships.empty()) {
			auto rel = [this](NativeCall& c, std::uint32_t a_other, bool a_ordered, std::function<bool(const WorldData::Relationship&)> a_match) {
				return NativeResult{ Value::Bool(FindRelationship(Self(c), a_other, a_ordered, a_match) != nullptr) };
			};
			vm.Bind("Actor.HasFamilyRelationship", [this, rel](NativeCall& c) {  // (akOther = None: anyone)
				return rel(c, ArgRef(c, 0), false, [this](const WorldData::Relationship& r) {
					auto it = world.associations.find(r.association);
					return it != world.associations.end() && (it->second.first & 0x1);
				});
			});
			vm.Bind("Actor.HasParentRelationship", [this, rel](NativeCall& c) {  // this actor is akOther's parent
				if (!ArgRef(c, 0)) return NativeResult{ Value::Bool(false) };
				return rel(c, ArgRef(c, 0), true, [this](const WorldData::Relationship& r) {
					auto it = world.associations.find(r.association);
					return it != world.associations.end() && Lower(it->second.second) == "parentchild";
				});
			});
			vm.Bind("Actor.HasAssociation", [rel](NativeCall& c) {  // (akAssociation, akOther = None)
				const auto assoc = ArgRef(c, 0);
				return rel(c, ArgRef(c, 1), false, [assoc](const WorldData::Relationship& r) { return r.association == assoc; });
			});
		}
		if (!world.factionRelations.empty()) {
			vm.Bind("Actor.IsHostileToActor", [this](NativeCall& c) { return NativeResult{ Value::Bool(FactionReaction(Self(c), ArgRef(c, 0)).value_or(0) == 1) }; });
		}
		if (_voices) {
			vm.Bind("ObjectReference.GetVoiceType", [this, obj](NativeCall& c) {
				const auto* t = Traits(BaseOf(Self(c)));
				return NativeResult{ obj(t ? t->voice : 0, "VoiceType") };
			});
		}
		if (!world.values.empty()) {
			vm.Bind("Form.GetGoldValue", [this](NativeCall& c) {
				auto it = world.values.find(BaseOf(Self(c)));
				return NativeResult{ Value::Int(it == world.values.end() ? 0 : it->second) };
			});
		}
		if (!world.sceneQuests.empty()) {
			vm.Bind("Scene.GetOwningQuest", [this, obj](NativeCall& c) {
				auto it = world.sceneQuests.find(Self(c));
				return NativeResult{ obj(it == world.sceneQuests.end() ? 0 : it->second, "Quest") };
			});
		}
		if (!world.spells.empty()) {
			vm.Bind("Actor.HasSpell", [this](NativeCall& c) {  // the NPC's own spells, plus/minus what scripts changed
				const auto spell = ArgRef(c, 0);
				auto       st = refs.find(Self(c));
				if (st != refs.end() && st->second.spellsAdded.count(spell)) return NativeResult{ Value::Bool(true) };
				if (st != refs.end() && st->second.spellsRemoved.count(spell)) return NativeResult{ Value::Bool(false) };
				auto& own = world.spells[BaseOf(Self(c))];
				return NativeResult{ Value::Bool(std::find(own.begin(), own.end(), spell) != own.end()) };
			});
		}
		if (!world.owners.empty()) {
			auto owner = [this](std::uint32_t a_ref) -> std::uint32_t {  // set by a script, else the reference's, else its cell's
				if (auto st = refs.find(a_ref); st != refs.end() && st->second.owner) return *st->second.owner;
				if (auto o = world.owners.find(a_ref); o != world.owners.end()) return o->second;
				auto r = world.refs.find(a_ref);
				auto o = r != world.refs.end() ? world.owners.find(r->second.cell) : world.owners.end();
				return o != world.owners.end() ? o->second : 0;
			};
			vm.Bind("ObjectReference.GetFactionOwner", [this, owner, obj](NativeCall& c) {
				const auto o = owner(Self(c));
				return NativeResult{ ClassOf(o) == "Faction" ? obj(o, "Faction") : Value::None() };
			});
			vm.Bind("ObjectReference.GetActorOwner", [this, owner, obj](NativeCall& c) {
				const auto o = owner(Self(c));
				return NativeResult{ ClassOf(o) == "ActorBase" ? obj(o, "ActorBase") : Value::None() };
			});
		}

		vm.Bind("Message.Show", [this](NativeCall& c) {
			Event("cmd Message.Show " + Hex(Self(c)));
			return NativeResult{ Value::Int(0) };  // the first button until players answer through the UI path
		});
	}
}
