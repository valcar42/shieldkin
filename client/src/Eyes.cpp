#include "Avatars.h"
#include "ConditionRules.h"
#include "Coop.h"
#include "Doors.h"
#include "Eyes.h"
#include "Gates.h"
#include "Gym.h"
#include "Loadouts.h"
#include "MainThread.h"

#include "Net.h"
#include "Npcs.h"
#include "Party.h"
#include "PuppetRules.h"
#include "Quests.h"
#include "StatePipe.h"
#include "Talk.h"

#include <array>
#include <atomic>
#include <cctype>
#include <cmath>
#include <chrono>
#include <filesystem>
#include <deque>
#include <fstream>
#include <mutex>
#include <string_view>
#include <thread>
#include <vector>

namespace shieldkin::eyes
{
	namespace
	{
		std::string Json(std::string_view a_text)
		{
			std::string out = "\"";
			for (const char c : a_text) {
				if (c == '"' || c == '\\') {
					out += '\\';
					out += c;
				} else if (static_cast<unsigned char>(c) < 0x20) {
					out += ' ';
				} else {
					out += c;
				}
			}
			return out + "\"";
		}

		std::string Point(const RE::NiPoint3& a_p) { return std::format("[{:.0f},{:.0f},{:.0f}]", a_p.x, a_p.y, a_p.z); }

		// (optional fields on a marker whose target is an actor: the playtest escalation refuses a console kill of an essential, protected or
		// unique actor (a story NPC) by these; an old reader ignores them, an old build lacks them. The target is always a quest alias' ref, so
		// "fills a quest alias" is true of every marker and is not repeated)
		std::string ActorFlags(RE::Actor* a_actor)
		{
			if (!a_actor) {
				return {};
			}
			const auto* base = a_actor->GetActorBase();
			return std::format(",\"essential\":{},\"protected\":{},\"unique\":{}", a_actor->IsEssential(), a_actor->IsProtected(), base && base->IsUnique());
		}

		std::string ServerPlaceOf(const RE::TESObjectREFR* a_ref);

		// A compass target's own conditions (QSTA's CTDA) as the engine's compass tests them: the target the subject, the player the target
		// of the test, and the objective's quest in the params (a condition run on one of its aliases resolves the alias in that quest).
		bool TargetShown(const RE::TESCondition& a_conditions, RE::TESObjectREFR* a_ref, RE::PlayerCharacter* a_player, RE::TESQuest* a_quest)
		{
			std::vector<RE::TESConditionItem*> items;
			for (auto* item = a_conditions.head; item; item = item->next) {
				items.push_back(item);
			}
			RE::ConditionCheckParams params(a_ref, a_player);
			params.quest = a_quest;
			return conditions::Hold(
				items, [&](RE::TESConditionItem* a_item) { return a_item->IsTrue(params); }, [](RE::TESConditionItem* a_item) { return a_item->data.flags.isOR; });
		}

		// The compass: each displayed objective's targets, where they are now.
		std::string Markers(RE::PlayerCharacter* a_player)
		{
			std::string out;
			const auto& objectives = REL::Module::IsVR() ? a_player->GetVRPlayerRuntimeData()->objectives : a_player->GetPlayerRuntimeData().objectives;
			int ord = -1;  // (the objective's place in the player's list: later is more recent)
			for (const auto& inst : objectives) {
				++ord;
				const auto* obj = inst.Objective;
				if (!obj || !obj->ownerQuest || inst.InstanceState != RE::QUEST_OBJECTIVE_STATE::kDisplayed) {
					continue;
				}
				for (std::uint32_t i = 0; i < obj->numTargets; ++i) {
					const auto* target = obj->targets ? obj->targets[i] : nullptr;
					auto        ref = target ? obj->ownerQuest->GetAliasedRef(target->alias).get() : nullptr;
					if (!ref) {
						continue;
					}
					// (qtype: the quest's kind, 1 = the main quest; cellId/interior: the cell the target stands in now, for a
					// target in another cell, whose pos is in that cell's own coordinates: the bots find the load door into it)
					const auto* rc = ref->GetParentCell();
					// (shown: the target's own conditions (QSTA's CTDA), which the engine's compass tests before it draws the target: an
					// objective lists every target it may ever point at. mq-run round 74, leg 6 (batch-1128-0715): MQ106's objective 20
					// "Locate the dragon burial site" lists KynesgroveTargetMarker 0002A971 (player not in Kynesgrove, stage < 70), Iddra
					// (in Kynesgrove, stage < 70) and the dragon mound 00032D9F (stage >= 70); the eyes gave all three and the pilots walked
					// to the village's marker after 72. The subject is the target, the player the target of the test: CK's conditions on
					// a quest target name the player explicitly (Run On: Reference PlayerRef) when they mean the player.)
					// (mq-run round 83, leg 5: the params carry the objective's quest. Without it a condition run on a quest alias finds no
					// reference and fails: MQ105's objective 10 lists Arngeir (GetStageDone(MQ105, 15) OR alias 55 HighHrothgarMapMarker's
					// GetMapMarkerVisible == 2), the High Hrothgar map marker (55 < 2 AND alias 56 IvarsteadMapMarker == 2) and Ivarstead's
					// (56 < 2 AND 55 < 2): exactly one shows in the engine's compass, and TESCondition::IsTrue(ref, player), whose params
					// have no quest, hid all three; the bots stood in Dragonsreach with "nothing marked" (batch-1128-2030/d78999bc).)
					const bool shown = TargetShown(target->conditions, ref.get(), a_player, obj->ownerQuest);
					// (obj: the objective's index, so the pilot knows which objectives one stage gave together, alternatives taken nearest
					// first: mq-run round 109, leg 12's MQ301 10 'Paarthurnax', 'Arngeir', 'Esbern' (tools/linux/objective_stages.json))
					out += std::format("{}{{\"quest\":\"{:08X}\",\"qtype\":{},\"text\":{},\"name\":{},\"id\":\"{:08X}\",\"pos\":{},\"here\":{},\"cellId\":\"{:08X}\",\"interior\":{},\"rworld\":\"{:X}\",\"actor\":{},\"ord\":{},\"obj\":{},\"shown\":{}{}}}",
						out.empty() ? "" : ",", obj->ownerQuest->GetFormID(), static_cast<int>(obj->ownerQuest->GetType()), Json(obj->displayText.c_str()), Json(ref->GetName()),
						ref->GetFormID(), Point(ref->GetPosition()), rc == a_player->GetParentCell(), rc ? rc->GetFormID() : 0u, rc && rc->IsInteriorCell(),
						ref->GetWorldspace() ? ref->GetWorldspace()->GetFormID() : 0u, ref->As<RE::Actor>() != nullptr, ord, static_cast<int>(obj->index), shown, ActorFlags(ref->As<RE::Actor>()) + ServerPlaceOf(ref.get()));
				}
			}
			return "[" + out + "]";
		}

		// (mq-run round 205, leg 13b) each displayed objective's target whose quest alias holds no reference in this game: Markers skips it,
		// and the pilot's 'goal: none' line names it ("no alias") so a goalless bot's log tells an empty alias from a hidden target.
		std::string NoAlias(RE::PlayerCharacter* a_player)
		{
			std::string out;
			const auto& objectives = REL::Module::IsVR() ? a_player->GetVRPlayerRuntimeData()->objectives : a_player->GetPlayerRuntimeData().objectives;
			for (const auto& inst : objectives) {
				const auto* obj = inst.Objective;
				if (!obj || !obj->ownerQuest || inst.InstanceState != RE::QUEST_OBJECTIVE_STATE::kDisplayed) {
					continue;
				}
				for (std::uint32_t i = 0; i < obj->numTargets; ++i) {
					const auto* target = obj->targets ? obj->targets[i] : nullptr;
					if (!target || obj->ownerQuest->GetAliasedRef(target->alias).get()) {
						continue;
					}
					out += std::format("{}{{\"quest\":\"{:08X}\",\"obj\":{},\"alias\":{},\"text\":{}}}", out.empty() ? "" : ",", obj->ownerQuest->GetFormID(),
						static_cast<int>(obj->index), static_cast<int>(target->alias), Json(obj->displayText.c_str()));
				}
			}
			return "[" + out + "]";
		}

		// (mq-run round 74, leg 6) a server NPC's marker: where the SERVER has it, `,"srv":{"space":..,"interior":..,"pos":[..],"age":..}`,
		// or nothing. This game's copy of a person the server runs can stand elsewhere (an unloaded copy left by its own engine: Freya's
		// Delphine at Riverwood while the server walked her to Kynesgrove's mound), and the compass points at the copy; the pilot goes to
		// (and asks for a trip toward) the server's place instead (tools/linux/gym/goalfile.compass_shown).
		std::string ServerPlaceOf(const RE::TESObjectREFR* a_ref)
		{
			std::uint32_t space = 0;
			float         p[3]{};
			double        age = 0.0;
			if (!a_ref || !a_ref->As<RE::Actor>() || !npcs::ServerPlace(npcs::ListId(a_ref), space, p, age) || !space) {
				return {};
			}
			const auto* form = RE::TESForm::LookupByID(space);
			const auto* cell = form ? form->As<RE::TESObjectCELL>() : nullptr;
			return std::format(",\"srv\":{{\"space\":\"{:08X}\",\"interior\":{},\"pos\":[{:.1f},{:.1f},{:.1f}],\"age\":{:.1f}}}", space, cell && cell->IsInteriorCell(), p[0], p[1], p[2], age);
		}

		// (r490) `srvp`: the server's place of the server-run NPCs that fill an alias of a running quest, `[{"id","space","interior","pos",
		// "age"}]`, whether or not a marker is on them. r488's gap (leg 07, MQ201 10): no marker named Delphine, she stood at the server's
		// place (Kynesgrove's mound) far from her editor spot, and the bots walked to the editor spot (tools/linux/actor_place.server_place
		// reads this after a marker's `srv`). Bounded: an actor a quest stage can name for a talk / follow / kill fills a running quest's
		// alias; the rest of the server's NPCs (with every NPC server-run, hundreds) are no goal's, and the ones near us are in `people`
		// already. At most kSrvpMax rows, from a fixed buffer (no allocation but the string), at the eyes' cadence (Compose, 5 Hz, main
		// thread); form ids only, the actor looked up anew each pass. Behind the eyes' own gate (Start: SHIELDKIN_NAME / [Test] Eyes).
		constexpr std::size_t kSrvpScan = 1024;  // (the server's placed NPCs read per pass; more: the rest, by form id, are not listed)
		constexpr std::size_t kSrvpMax = 32;     // (rows written: a quest stage names a handful of people)

		bool InRunningQuestAlias(RE::TESObjectREFR* a_ref)
		{
			auto* arr = a_ref ? a_ref->extraList.GetByType<RE::ExtraAliasInstanceArray>() : nullptr;
			if (!arr) {
				return false;
			}
			for (auto* info : arr->aliases) {
				if (info && info->quest && info->alias && info->quest->IsRunning()) {
					return true;
				}
			}
			return false;
		}

		std::string ServerPlaces()
		{
			static std::array<npcs::ServerPlaceRow, kSrvpScan> rows;  // (Compose's only: the main thread)
			static bool                                         overLogged = false;
			const std::size_t                                   all = npcs::ServerPlaces(rows.data(), rows.size());
			if (all > rows.size() && !overLogged) {
				overLogged = true;
				logger::info("eyes: srvp reads the first {} of the server's {} placed NPCs (by form id)", rows.size(), all);
			}
			std::string out;
			std::size_t n = 0;
			for (std::size_t i = 0; i < (std::min)(all, rows.size()) && n < kSrvpMax; ++i) {
				const auto& r = rows[i];
				auto*       actor = RE::TESForm::LookupByID<RE::Actor>(r.formId);
				if (!actor || !InRunningQuestAlias(actor)) {
					continue;
				}
				const auto* form = RE::TESForm::LookupByID(r.space);
				const auto* cell = form ? form->As<RE::TESObjectCELL>() : nullptr;
				out += std::format("{}{{\"id\":\"{:08X}\",\"space\":\"{:08X}\",\"interior\":{},\"pos\":[{:.1f},{:.1f},{:.1f}],\"age\":{:.1f}}}", n ? "," : "",
					r.formId, r.space, cell && cell->IsInteriorCell(), r.pos[0], r.pos[1], r.pos[2], r.age);
				++n;
			}
			return "[" + out + "]";
		}

		// The hinged doors near the player (not load doors), as a player sees them: open or not, and locked (the crosshair
		// shows "Locked"). The pilot uses a door on its route only when it is closed: with three bots on one route a door used
		// by each in turn went open, closed, open and shut the one behind out.
		std::string Doors(RE::PlayerCharacter* a_player)
		{
			std::string out;
			RE::TES::GetSingleton()->ForEachReferenceInRange(a_player, 600.0f, [&](RE::TESObjectREFR* r) {
				auto* base = r ? r->GetBaseObject() : nullptr;
				if (base && base->Is(RE::FormType::Door) && !r->extraList.HasType(RE::ExtraDataType::kTeleport) && !r->IsDisabled()) {
					using O = RE::BGSOpenCloseForm::OPEN_STATE;
					const auto o = RE::BGSOpenCloseForm::GetOpenState(r);
					out += std::format("{}{{\"id\":\"{:08X}\",\"open\":{},\"state\":{},\"locked\":{}}}", out.empty() ? "" : ",", r->GetFormID(),
						o == O::kOpen || o == O::kOpening, static_cast<int>(o), r->IsLocked());
				}
				return RE::BSContainer::ForEachResult::kContinue;
			});
			return "[" + out + "]";
		}

		// (mq-run round 347, [Experimental] GaleEyes) The two gales on the path up the Throat of the World, as a player sees them: the wind
		// wall is up while its trigger is enabled (Clear Skies disables it for a while). A row only for a trigger whose cell is attached
		// here (a disabled reference has no 3D, so the cell is the test); tools/linux/gale_shout.py walks on through one that is off.
		std::string Gales()
		{
			if (!gates::Get().galeEyes) {
				return "[]";
			}
			static constexpr std::pair<RE::FormID, RE::FormID> kGales[] = { { 0x00105965, 0x00106384 }, { 0x0010F764, 0x0010F765 } };  // (trigger, wall)
			std::string out;
			for (const auto& [trigger, wall] : kGales) {
				auto* r = RE::TESForm::LookupByID<RE::TESObjectREFR>(trigger);
				auto* cell = r ? r->GetParentCell() : nullptr;
				if (!cell || !cell->IsAttached()) {
					continue;
				}
				out += std::format("{}{{\"id\":\"{:08X}\",\"wall\":\"{:08X}\",\"on\":{}}}", out.empty() ? "" : ",", trigger, wall, !r->IsDisabled());
			}
			return "[" + out + "]";
		}

		// The swinging traps near the player, as a player sees them move: {"<ref>": the angle (radians) of its animated part about that part's
		// own y axis}. A looping blade (TrapBladeSwinging01: Blade01, a NiTransformController swinging it about y, 2.33 s a cycle) keeps
		// swinging once its tripwire is crossed, and a player crosses it in the gap between swings; the pilot times the gap from these
		// (tools/linux/hazards.py BladeGate). nav-trap-hall-full, batch-1119-1035/-1149: the bots walked into the hall's three looping blades
		// and stood in them (103 hp each run). The activators in reach whose 3D has a child node with a controller; at most 24.
		std::unordered_set<RE::FormID> g_swingSaid;  // (the references whose moving part was logged; bounded; under g_swingLock: Compose
		std::mutex                     g_swingLock;  //  runs off the main thread now and then)

		std::string Swings(RE::PlayerCharacter* a_player)
		{
			std::string out;
			int         n = 0;
			RE::TES::GetSingleton()->ForEachReferenceInRange(a_player, 1500.0f, [&](RE::TESObjectREFR* r) {
				auto* base = r ? r->GetBaseObject() : nullptr;
				if (!base || !base->Is(RE::FormType::Activator) || r->IsDisabled() || !r->Is3DLoaded()) {
					return RE::BSContainer::ForEachResult::kContinue;
				}
				auto* root = r->Get3D();
				auto* node = root ? root->AsNode() : nullptr;
				if (!node) {
					return RE::BSContainer::ForEachResult::kContinue;
				}
				// The swinging part: the blade's own node by name (the mesh's Blade01), else a child that carries a controller. The
				// controller test alone found nothing in any run (nav-trap-blades, batch-1124-2042, and every batch since 11-19: the pilot
				// logged "eyes swings: 0" by the hall's three blades); the node's local turn is what moves it whatever drives it (the
				// mesh's NiTransformController or the reference's animation graph). Which one was found is logged once per reference.
				RE::NiAVObject* o = root->GetObjectByName("Blade01");
				const char*     how = "by name";
				if (!o) {
					how = "by controller";
					for (auto& c : node->GetChildren()) {
						if (c && c->GetControllers()) {
							o = c.get();
							break;
						}
					}
				}
				if (o) {
					std::scoped_lock l(g_swingLock);
					if (g_swingSaid.size() < 256 && g_swingSaid.insert(r->GetFormID()).second) {
						SKSE::log::info("eyes: swings: {:08X}'s moving part found {} ('{}', controller {})", r->GetFormID(), how, o->name.c_str(),
							o->GetControllers() ? "yes" : "no");
					}
					const auto& m = o->local.rotate;
					out += std::format("{}\"{:08X}\":{:.3f}", out.empty() ? "" : ",", r->GetFormID(), std::atan2(m.entry[0][2], m.entry[0][0]));
					++n;
				}
				return n >= 24 ? RE::BSContainer::ForEachResult::kStop : RE::BSContainer::ForEachResult::kContinue;
			});
			return "{" + out + "}";
		}

		std::string People(RE::PlayerCharacter* a_player)
		{
			std::string out;
			const auto  me = a_player->GetPosition();
			for (const auto& h : RE::ProcessLists::GetSingleton()->highActorHandles) {
				auto a = h.get();
				// (round 307, FlyerSight) a dragon the server flies at any distance while loaded here: the pilot aims a Shout at it (round 304)
				if (!a || a.get() == a_player ||
					!shieldkin::puppet::ListActor(a->GetPosition().GetDistance(me), gates::Get().flyerSight, npcs::ServerFlies(npcs::ListId(a.get())), a->Is3DLoaded())) {
					continue;
				}
				// "seat": the furniture it sits in (or is sitting down in), "" standing: a quest's meeting marker is often that seat, and the pilot
				// talks to its occupant (tools/train/interact_rules.py seat_occupant: MQ201 40, Malborn in the MalbornMeet chair)
				const auto* st = a->AsActorState();
				const auto  ss = st ? st->GetSitSleepState() : RE::SIT_SLEEP_STATE::kNormal;
				const bool  seated = ss == RE::SIT_SLEEP_STATE::kIsSitting || ss == RE::SIT_SLEEP_STATE::kWantToSit || ss == RE::SIT_SLEEP_STATE::kWaitingForSitAnim;
				auto        furn = seated ? a->GetOccupiedFurniture().get() : nullptr;
				// "at_me" (r954): hostile to OUR player in this engine, or fighting them. "hostile" is the party's word (PartyFoe): a guard that
				// answers one player's crime is a party foe on every screen (probe-r882-crime-server-facts, batch-1222-1147)
				// "body": another player's body here (mq-run round 149: a person the story made at run time has an FF id too, MQ303's
				// gatekeeper, and the pilot took every FF id for a mate and never walked up to talk to him)
				out += std::format("{}{{\"name\":{},\"id\":\"{:08X}\",\"pos\":{},\"dead\":{},\"hostile\":{},\"combat\":{},\"seat\":\"{}\",\"body\":{},\"at_me\":{}}}", out.empty() ? "" : ",",
					Json(a->GetName()), a->GetFormID(), Point(a->GetPosition()), a->IsDead(), statepipe::PartyFoe(a.get()), a->IsInCombat(),
					furn ? std::format("{:08X}", furn->GetFormID()) : std::string(), avatars::IsBody(a.get()),
					a->IsHostileToActor(a_player) || a->GetActorRuntimeData().currentCombatTarget.get().get() == a_player);
			}
			return "[" + out + "]";
		}

		// The story's progress as this game's own quest objects have it (the server's stages are applied to them):
		// MQ101 and its attack, which say which stretch of Helgen the party is at where position alone can't.
		std::string Stages()
		{
			std::string out;
			for (const auto& [name, id] : { std::pair{ "MQ101", 0x0003372Bu }, std::pair{ "MQ101DragonAttack", 0x000D0593u } }) {
				auto* q = RE::TESForm::LookupByID<RE::TESQuest>(id);
				out += std::format("{}\"{}\":{}", out.empty() ? "" : ",", name, q ? q->GetCurrentStageID() : 0);
			}
			// Who the story has us follow: MQ101's PlayerFriend (alias 73: Hadvar or Ralof, whoever the party chose
			// at the keep; the other one may still be in sight, leading nobody).
			auto*       mq101 = RE::TESForm::LookupByID<RE::TESQuest>(0x0003372B);
			const auto  friendRef = mq101 ? mq101->GetAliasedRef(73).get() : nullptr;
			const char* friendName = friendRef ? friendRef->GetDisplayFullName() : nullptr;
			out += std::format(",\"friend\":{}", Json(friendName ? friendName : ""));
			return "{" + out + "}";
		}

		std::string Menus()
		{
			std::string out;
			auto*       ui = RE::UI::GetSingleton();
			for (const auto* m : { "Dialogue Menu", "MessageBoxMenu", "RaceSex Menu", "Loading Menu", "Main Menu", "CalibrationOptionMenu",
					 "Journal Menu", "TweenMenu", "InventoryMenu", "ContainerMenu", "Book Menu", "Lockpicking Menu", "Sleep/Wait Menu", "Console", "Tutorial Menu",
					 "GiftMenu", "BarterMenu", "MagicMenu", "Training Menu", "StatsMenu", "MapMenu", "FavoritesMenu", "WSActivateRollover" }) {
				if (ui->IsMenuOpen(m)) {
					out += std::format("{}{}", out.empty() ? "" : ",", Json(m));
				}
			}
			return "[" + out + "]";
		}

		std::string Lines()
		{
			std::string out;
			auto*       topics = RE::MenuTopicManager::GetSingleton();
			if (!topics || !topics->dialogueList) {
				return "[]";
			}
			for (auto* d : *topics->dialogueList) {
				if (d) {
					out += std::format("{}{}", out.empty() ? "" : ",", Json(d->topicText.c_str()));
				}
			}
			return "[" + out + "]";
		}

		// The highlighted line of the dialogue menu is the list clip's iSelectedIndex in the menu's Flash movie (the topic manager
		// keeps no highlight: its selectedResponseNode is the line being answered). Found by walking the movie once, then read.
		std::atomic<int> g_sel{ -1 };
		std::string      g_selPath;
		double           g_selTried = 0.0;

		void FindSel(const RE::GFxValue& a_obj, const std::string& a_path, int a_level, std::string& a_out)
		{
			if (!a_out.empty() || a_level > 7) {
				return;
			}
			a_obj.VisitMembers([&](const char* a_name, const RE::GFxValue& a_val) {
				if (!a_out.empty() || std::string_view(a_name) == "_parent") {
					return;
				}
				if (std::string_view(a_name) == "iSelectedIndex" && a_val.IsNumber()) {
					a_out = a_path + "." + a_name;
					return;
				}
				if (a_val.IsObject() || a_val.IsDisplayObject()) {
					FindSel(a_val, a_path + "." + a_name, a_level + 1, a_out);
				}
			});
		}

		// Every iSelectedIndex in a movie (bounded): a GiftMenu / inventory-style movie has two lists (the category strip and the item list), and the
		// first one FindSel meets may be the category strip, which moves the category and never the item (the give-item gym scene, 2026-10-31).
		void CollectSel(const RE::GFxValue& a_obj, const std::string& a_path, int a_level, std::vector<std::string>& a_out, int& a_budget)
		{
			if (a_level > 7 || a_out.size() >= 12 || a_budget <= 0) {
				return;
			}
			a_obj.VisitMembers([&](const char* a_name, const RE::GFxValue& a_val) {
				if (std::string_view(a_name) == "_parent" || a_out.size() >= 12 || --a_budget <= 0) {
					return;
				}
				if ((std::string_view(a_name) == "iSelectedIndex" || std::string_view(a_name) == "selectedIndex") && a_val.IsNumber()) {
					a_out.push_back(a_path + "." + a_name);
					return;
				}
				if (a_val.IsObject() || a_val.IsDisplayObject()) {
					CollectSel(a_val, a_path + "." + a_name, a_level + 1, a_out, a_budget);
				}
			});
		}

		// Which of the found lists is the one holding the entries the player gives / buys: the item list, not the category strip.
		std::string PickItemList(const std::vector<std::string>& a_paths)
		{
			const auto lower = [](std::string s) {
				for (auto& c : s) {
					c = static_cast<char>(std::tolower(static_cast<unsigned char>(c)));
				}
				return s;
			};
			for (const auto& p : a_paths) {
				const auto l = lower(p);
				// (not the item CARD's four-line placeholder list: it is not the inventory; give-item e03efcb4 chose it and 8 "entries" moved nothing)
				if (l.find("itemlist") != std::string::npos && l.find("categor") == std::string::npos && l.find("itemcard") == std::string::npos) {
					return p;
				}
			}
			for (const auto& p : a_paths) {
				const auto l = lower(p);
				if (l.find("categor") == std::string::npos && l.find("itemcard") == std::string::npos) {
					return p;
				}
			}
			for (const auto& p : a_paths) {
				if (lower(p).find("categor") == std::string::npos) {
					return p;
				}
			}
			return a_paths.empty() ? std::string() : a_paths.front();
		}

		void RefreshSel()  // on the UI thread
		{
			auto* ui = RE::UI::GetSingleton();
			if (!ui || !ui->IsMenuOpen("Dialogue Menu")) {
				g_sel = -1;
				return;
			}
			auto menu = ui->GetMenu("Dialogue Menu");
			if (!menu || !menu->uiMovie) {
				g_sel = -1;
				return;
			}
			RE::GFxValue v;
			if (!g_selPath.empty() && menu->uiMovie->GetVariable(&v, g_selPath.c_str()) && v.IsNumber()) {
				g_sel = static_cast<int>(v.GetNumber());
				return;
			}
			g_sel = -1;
			const double now = std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count();
			RE::GFxValue root;
			if (now - g_selTried < 2.0 || !menu->uiMovie->GetVariable(&root, "_root")) {
				return;
			}
			g_selTried = now;
			std::string found;
			FindSel(root, "_root", 0, found);
			g_selPath = found;
			logger::info("eyes: the dialogue menu's highlighted line: {}", found.empty() ? "no iSelectedIndex found in its movie" : found);
			if (!found.empty() && menu->uiMovie->GetVariable(&v, found.c_str()) && v.IsNumber()) {
				g_sel = static_cast<int>(v.GetNumber());
			}
		}

		// Move a menu's highlight to an entry by writing its list clip's iSelectedIndex (the stick does not move it in VR: m9k2/m9k3; the
		// text-matching !clicktext finds no clip with the line's words: the list draws its entries itself). The Dialogue Menu's path is the one
		// RefreshSel found; another menu's list is looked for in its movie. On the UI thread.
		bool DoSelectLine(const std::string& a_menu, int a_index)
		{
			auto* ui = RE::UI::GetSingleton();
			auto  menu = ui && ui->IsMenuOpen(a_menu) ? ui->GetMenu(a_menu) : nullptr;
			if (!menu || !menu->uiMovie) {
				return false;
			}
			std::string path = a_menu == "Dialogue Menu" ? g_selPath : std::string();
			if (path.empty()) {
				RE::GFxValue root;
				if (menu->uiMovie->GetVariable(&root, "_root")) {
					std::vector<std::string> found;
					int                      budget = 20000;
					// SkyUI's inventory list (GiftMenu / BarterMenu / ContainerMenu / InventoryMenu) keeps its highlight in a property the member walk may not
					// list (the e03efcb4 walk found only the item card's lists): ask for it by name first. A number back means it is the list.
					for (const char* known : { "_root.Menu_mc.inventoryLists.itemList.iSelectedIndex", "_root.Menu_mc.inventoryLists.itemList.selectedIndex",
							 "_root.Menu_mc.inventoryLists.panelContainer.itemList.iSelectedIndex", "_root.Menu_mc.inventoryLists.panelContainer.itemList.selectedIndex" }) {
						RE::GFxValue probe;
						if (path.empty() && menu->uiMovie->GetVariable(&probe, known) && probe.IsNumber()) {
							path = known;
						}
					}
					if (path.empty()) {
						CollectSel(root, "_root", 0, found, budget);
						path = PickItemList(found);
					}
					std::string all;
					for (const auto& f : found) {
						all += (all.empty() ? "" : ", ") + f;
					}
					logger::info("eyes: {}: lists with an iSelectedIndex: [{}]; using {}", a_menu, all, path.empty() ? "none" : path);
				}
			}
			if (path.empty()) {
				logger::info("eyes: {}: no iSelectedIndex found to move to {}", a_menu, a_index);
				return false;
			}
			RE::GFxValue v(static_cast<double>(a_index));
			const bool   ok = menu->uiMovie->SetVariable(path.c_str(), v);
			logger::info("eyes: {} entry {} selected through {}: {}", a_menu, a_index, path, ok ? "set" : "refused");
			if (a_menu != "Dialogue Menu") {
				// what the list holds and what is highlighted now (the GiftMenu gave nothing with every call "ok": batch-1110-1646)
				const auto list = path.substr(0, path.rfind('.'));
				RE::GFxValue n, sel, txt, cnt;
				menu->uiMovie->GetVariable(&n, (list + ".entryList.length").c_str());
				menu->uiMovie->GetVariable(&sel, (list + ".selectedIndex").c_str());
				if (!sel.IsNumber() || static_cast<int>(sel.GetNumber()) != a_index) {
					// (mq-run round 83, stall-mq206-15-read / stall-tg00-20-plant, batch-1128-2103: the write said "set" and the list still read
					// selectedIndex -1, so ItemTransfer and A moved nothing three rounds running. The list's own setter, the call its mouse and
					// keys make (BSScrollingList.doSetSelectedIndex(index, keyboardOrMouse)), then read again)
					RE::GFxValue obj;
					if (menu->uiMovie->GetVariable(&obj, list.c_str()) && obj.IsObject()) {
						RE::GFxValue args[2] = { RE::GFxValue(static_cast<double>(a_index)), RE::GFxValue(0.0) };
						const bool called = obj.Invoke("doSetSelectedIndex", nullptr, args, 2);
						menu->uiMovie->GetVariable(&sel, (list + ".selectedIndex").c_str());
						logger::info("eyes: {} list {}: the write left selectedIndex off; {}.doSetSelectedIndex({}, 0): {}, now {}", a_menu, list, list, a_index,
							called ? "ok" : "the call failed", sel.IsNumber() ? sel.GetNumber() : -1.0);
					}
				}
				menu->uiMovie->GetVariable(&txt, (list + ".selectedEntry.text").c_str());
				menu->uiMovie->GetVariable(&cnt, (list + ".selectedEntry.count").c_str());
				logger::info("eyes: {} list {}: {} entries, selectedIndex {}, selected '{}' x{}", a_menu, list, n.IsNumber() ? n.GetNumber() : -1.0,
					sel.IsNumber() ? sel.GetNumber() : -1.0, txt.IsString() ? txt.GetString() : "", cnt.IsNumber() ? cnt.GetNumber() : -1.0);
			}
			return ok;
		}

		// Move the InventoryMenu's highlight onto the entry of one item base (dev: `!gym item InventoryMenu <base hex>`): a person finds the book
		// in the list by its name, and so does the bot: the base's name is looked for in the Flash list's entryList (each entry's `text`), and
		// that index is selected as DoSelectLine does. On the UI thread. (stall-mq201-205-read: the dossier is read from the inventory, its onRead
		// sets MQ201 190.) The first version walked the C++ ItemList (the InventoryMenu's runtime data at CommonLib's VR offset, never checked
		// in VR): Bjorn's game stopped dead inside it, its log ending in this task with the InventoryMenu up for good (gym batch-1117-0623).
		// Only the movie is read now.
		bool DoSelectItem(const std::string& a_menu, RE::FormID a_base)
		{
			auto* ui = RE::UI::GetSingleton();
			// (the ContainerMenu's list is the same inventoryLists.panelContainer.itemList, its swf dump in batch-1117-0623: the container skill
			// takes a named item alone, not Take All)
			if (!ui || (a_menu != RE::InventoryMenu::MENU_NAME && a_menu != RE::ContainerMenu::MENU_NAME) || !ui->IsMenuOpen(a_menu)) {
				logger::info("eyes: {}: not open (or not the InventoryMenu / ContainerMenu): item {:08X} not selected", a_menu, a_base);
				return false;
			}
			auto menu = ui->GetMenu(a_menu);
			if (!menu || !menu->uiMovie) {
				logger::info("eyes: {}: no movie", a_menu);
				return false;
			}
			const auto*       form = RE::TESForm::LookupByID(a_base);
			const std::string name = form && form->GetName() ? form->GetName() : "";
			if (name.empty()) {
				logger::info("eyes: {}: base {:08X} has no name to look for", a_menu, a_base);
				return false;
			}
			for (const char* list : { "_root.Menu_mc.inventoryLists.itemList", "_root.Menu_mc.inventoryLists.panelContainer.itemList" }) {
				RE::GFxValue entries;
				if (!menu->uiMovie->GetVariable(&entries, (std::string(list) + ".entryList").c_str()) || !entries.IsArray()) {
					continue;
				}
				const std::uint32_t n = entries.GetArraySize();
				for (std::uint32_t k = 0; k < n; ++k) {
					RE::GFxValue e, txt;
					if (entries.GetElement(k, &e) && e.IsObject() && e.GetMember("text", &txt) && txt.IsString() && txt.GetString() &&
						std::string(txt.GetString()).rfind(name, 0) == 0) {
						logger::info("eyes: {}: base {:08X} '{}' is entry {} of {} in {}", a_menu, a_base, name, k, n, list);
						return DoSelectLine(a_menu, static_cast<int>(k));
					}
				}
				logger::info("eyes: {}: base {:08X} '{}' not among the {} entries of {}", a_menu, a_base, name, n, list);
			}
			return false;
		}

		// Choose an entry the way the menu's own list does, for a bot whose trigger does not (the VR trigger picks what the laser hovers, and nothing hovers):
		// how 1 = the movie's own "TopicClicked" callback with the entry's index (what the Dialogue Menu's list calls when a line is pressed),
		// how 2 = the list clip's onItemPress(1) (what Enter / a click does: it dispatches "itemPress" for the highlighted entry). On the UI thread.
		// A menu's own callback by name (GameDelegate.call), the way its Flash side calls into the game: "TopicClicked" [n] in the Dialogue Menu,
		// "TakeAllItems" [] in the ContainerMenu (the strings of both are in the exe's callback table). On the UI thread.
		// a_flag >= 0 appends a bool after the numbers: "ItemTransfer" [count, viewingContainer] moves the item list's highlighted entry (its
		// selectedIndex, read by the exe's ItemList +0x8807C0) out of the container (true) or out of the player's pack (false); a number in
		// that place reads as false (the bool's byte of a double 1.0 is 0).
		bool DoCallMenu(const std::string& a_menu, const std::string& a_callback, const std::vector<double>& a_args, int a_flag = -1)
		{
			auto* ui = RE::UI::GetSingleton();
			auto  menu = ui && ui->IsMenuOpen(a_menu) ? ui->GetMenu(a_menu) : nullptr;
			if (!menu || !menu->uiMovie) {
				logger::info("eyes: {}: not open, {} not called", a_menu, a_callback);
				return false;
			}
			RE::GFxValue params, args[2];
			menu->uiMovie->CreateArray(&params);
			for (const double d : a_args) {
				RE::GFxValue v(d);
				params.PushBack(v);
			}
			if (a_flag >= 0) {
				RE::GFxValue b(a_flag != 0);
				params.PushBack(b);
			}
			args[0] = a_callback.c_str();
			args[1] = params;
			const bool ok = menu->uiMovie->Invoke("_global.gfx.io.GameDelegate.call", nullptr, args, 2);
			logger::info("eyes: {}: {} called with {} argument(s){}: {}", a_menu, a_callback, a_args.size(), a_flag < 0 ? "" : a_flag ? " and true" : " and false",
				ok ? "ok" : "the call failed");
			return ok;
		}

		// A method of a clip in a menu's movie by its path, with numbers (dev: `!gym invoke <menu> <path.method> [numbers]`): e.g. the
		// inventory lists' showItemsList, which moves the focus from the category strip into the item list. On the UI thread.
		bool DoInvokeMenu(const std::string& a_menu, const std::string& a_path, const std::vector<double>& a_args)
		{
			auto* ui = RE::UI::GetSingleton();
			auto  menu = ui && ui->IsMenuOpen(a_menu) ? ui->GetMenu(a_menu) : nullptr;
			const auto dot = a_path.rfind('.');
			if (!menu || !menu->uiMovie || dot == std::string::npos) {
				logger::info("eyes: {}: not open (or no method in '{}'), not invoked", a_menu, a_path);
				return false;
			}
			RE::GFxValue obj;
			if (!menu->uiMovie->GetVariable(&obj, a_path.substr(0, dot).c_str()) || !obj.IsObject()) {
				logger::info("eyes: {}: {} not found", a_menu, a_path.substr(0, dot));
				return false;
			}
			std::vector<RE::GFxValue> args;
			for (const double d : a_args) {
				args.emplace_back(d);
			}
			const bool ok = obj.Invoke(a_path.substr(dot + 1).c_str(), nullptr, args.empty() ? nullptr : args.data(), args.size());
			logger::info("eyes: {}: {}({} argument(s)): {}", a_menu, a_path, a_args.size(), ok ? "ok" : "the call failed");
			return ok;
		}

		bool DoActivateLine(const std::string& a_menu, int a_index, int a_how)
		{
			auto* ui = RE::UI::GetSingleton();
			auto  menu = ui && ui->IsMenuOpen(a_menu) ? ui->GetMenu(a_menu) : nullptr;
			if (!menu || !menu->uiMovie) {
				return false;
			}
			if (a_how == 1) {
				return DoCallMenu(a_menu, "TopicClicked", { static_cast<double>(a_index) });
			}
			std::string path = a_menu == "Dialogue Menu" ? g_selPath : std::string();
			// an inventory menu's item list first, the one DoSelectLine moved (the member walk's first iSelectedIndex is the item CARD's
			// List_mc: gym batch-1110-0739 pressed ItemCard_mc.CardList_mc.List_mc on 8 entries and the GiftMenu never gave the sword)
			for (const char* known : { "_root.Menu_mc.inventoryLists.itemList", "_root.Menu_mc.inventoryLists.panelContainer.itemList" }) {
				RE::GFxValue probe;
				if (path.empty() && menu->uiMovie->GetVariable(&probe, (std::string(known) + ".selectedIndex").c_str()) && probe.IsNumber()) {
					path = std::string(known) + ".iSelectedIndex";
				}
			}
			if (path.empty()) {
				RE::GFxValue root;
				if (menu->uiMovie->GetVariable(&root, "_root")) {
					FindSel(root, "_root", 0, path);
				}
			}
			const std::string tail = ".iSelectedIndex";
			if (path.size() <= tail.size() || path.compare(path.size() - tail.size(), tail.size(), tail) != 0) {
				logger::info("eyes: {}: no list found to press entry {}", a_menu, a_index);
				return false;
			}
			path.resize(path.size() - tail.size());
			RE::GFxValue list;
			if (!menu->uiMovie->GetVariable(&list, path.c_str())) {
				logger::info("eyes: {}: list {} not found", a_menu, path);
				return false;
			}
			RE::GFxValue arg(1.0);
			const bool   ok = list.Invoke("onItemPress", nullptr, &arg, 1);
			logger::info("eyes: {} entry {}: {}.onItemPress(1): {}", a_menu, a_index, path, ok ? "ok" : "the call failed");
			return ok;
		}

		// What a person reads off a conversation's menu without the words: for each line, whether it is a line of a quest
		// that is on this player's list (a displayed objective), whether that quest's objective points at the person
		// talking to us, whether we said it before, whether it is a goodbye, and whether it opens a menu (barter, gift,
		// training, repair, recharge, favour). `sel` is the highlighted line. The bots' dialogue choice (tools/train/
		// dialogue.py) scores the lines from these; the text is not needed.
		std::string Topics(RE::PlayerCharacter* a_player)
		{
			auto* topics = RE::MenuTopicManager::GetSingleton();
			if (!topics || !topics->dialogueList) {
				return "{\"speaker\":\"\",\"sel\":-1,\"list\":[]}";
			}
			const auto  speaker = topics->speaker.get();
			const auto& objectives = REL::Module::IsVR() ? a_player->GetVRPlayerRuntimeData()->objectives : a_player->GetPlayerRuntimeData().objectives;
			// quest: the line belongs to a quest the story has under way (a stage set, not done) or one with a displayed objective on
			// the player's list; target: the person talking to us is the one that quest is about (they fill one of its aliases) or
			// a displayed objective of it points at them.
			const auto onList = [&](const RE::TESQuest* q) {
				if (!q) {
					return false;
				}
				if (q->GetCurrentStageID() > 0 && !q->IsCompleted()) {
					return true;
				}
				for (const auto& inst : objectives) {
					const auto* obj = inst.Objective;
					if (obj && obj->ownerQuest == q && inst.InstanceState == RE::QUEST_OBJECTIVE_STATE::kDisplayed) {
						return true;
					}
				}
				return false;
			};
			const auto aboutSpeaker = [&](const RE::TESQuest* q) {
				if (!q || !speaker) {
					return false;
				}
				for (const auto* alias : q->aliases) {
					if (alias && q->GetAliasedRef(alias->aliasID).get().get() == speaker.get()) {
						return true;
					}
				}
				return false;
			};
			std::string out;
			int         index = 0;
			const int   sel = g_sel;
			for (auto* d : *topics->dialogueList) {
				if (!d) {
					continue;
				}
				const auto* topic = d->parentTopic;
				const int   type = topic ? static_cast<int>(topic->data.type.get()) : -1;
				const int   sub = topic ? static_cast<int>(topic->data.subtype.get()) : -1;
				using Sub = RE::DIALOGUE_DATA::Subtype;
				const bool bye = sub == static_cast<int>(Sub::kGoodBye) || sub == static_cast<int>(Sub::kBarterExit) || sub == static_cast<int>(Sub::kRepairExit) ||
				                 sub == static_cast<int>(Sub::kRechargeExit) || sub == static_cast<int>(Sub::kTrainingExit) || d->unk12;
				const bool menu = type == static_cast<int>(RE::DIALOGUE_TYPE::kService) || sub == static_cast<int>(Sub::kAskGift) || sub == static_cast<int>(Sub::kGift) ||
				                  sub == static_cast<int>(Sub::kTraining) || sub == static_cast<int>(Sub::kRepair) || sub == static_cast<int>(Sub::kRecharge) ||
				                  sub == static_cast<int>(Sub::kAskFavor) || sub == static_cast<int>(Sub::kFavor);
				out += std::format("{}{{\"quest\":{},\"target\":{},\"said\":{},\"bye\":{},\"menu\":{},\"type\":{},\"sub\":{},\"qid\":\"{:08X}\",\"tid\":\"{:08X}\",\"info\":\"{:08X}\",\"vote\":{}}}",
					out.empty() ? "" : ",", onList(d->parentQuest) ? 1 : 0, onList(d->parentQuest) && aboutSpeaker(d->parentQuest) ? 1 : 0, d->neverSaid ? 0 : 1, bye && !menu ? 1 : 0, menu ? 1 : 0,
					type, sub, d->parentQuest ? d->parentQuest->GetFormID() : 0u, topic ? topic->GetFormID() : 0u, d->parentTopicInfo ? d->parentTopicInfo->GetFormID() : 0u,
					speaker && topic && shieldkin::talk::VoteLine(speaker->GetFormID(), topic->GetFormID()) ? 1 : 0);   // (vote: a party conversation's line the party votes on)
				++index;
			}
			// cur: the INFO the speaker is saying now (valid while they talk): the line that was chosen, when it equals an entry's "info"
			return std::format("{{\"speaker\":\"{:08X}\",\"sel\":{},\"cur\":\"{:08X}\",\"list\":[{}]}}", speaker ? speaker->GetFormID() : 0u, sel,
				topics->currentTopicInfo ? topics->currentTopicInfo->GetFormID() : 0u, out);
		}

		// Which way the stick walks you: in VR with wand-directed movement, where the left hand points (its world
		// forward, +Y), as a compass heading (0 = north, clockwise). Off VR, the player's facing. (The eyes' "heading". Not where a
		// swing goes: that is the body's facing, the eyes' "facing" (r766). The pilot's wand mode leaves the wand turned to its last
		// walk step on a held player, so the two part: assault-body-guard's swings were judged on it and held, batch-1216-0856.)
		float WalkHeading(RE::PlayerCharacter* a_player)
		{
			if (REL::Module::IsVR()) {
				if (auto* vr = a_player->GetVRNodeData(); vr && vr->LeftWandNode) {
					const auto f = vr->LeftWandNode->world.rotate * RE::NiPoint3{ 0.0f, 1.0f, 0.0f };
					if (std::abs(f.x) + std::abs(f.y) > 1e-3f) {
						return std::atan2(f.x, f.y);
					}
				}
			}
			return a_player->GetAngleZ();
		}

		// The player's Shout, for telling "the bot never shouted" from "it shouted and the quest did not react": the shout equipped
		// (the actor's selectedPower: a TESShout, or a power), its words learned/unlocked, the voice recovery left (the process's
		// voiceRecoveryTime, counts down in seconds), the last voice spell cast (TESSpellCastEvent from the player for a spell of
		// the voice-power type; wall-clock ms, the same clock as "t") and who a magic effect from the player landed on within 2 s of it
		// (TESMagicEffectApplyEvent, caster == the player; the quest scripts' OnMagicEffectApply needs the same event).
		struct VoiceState
		{
			std::mutex                                                  lock;
			std::int64_t                                                castAt = 0;
			std::uint32_t                                               castSpell = 0;
			std::uint32_t                                               castShout = 0;  // (what was equipped at the cast)
			std::uint32_t                                               casts = 0;
			std::deque<std::tuple<std::int64_t, std::uint32_t, std::string, std::uint32_t>> applied;  // (ms, target, name, effect)
		};
		VoiceState g_voice;

		std::int64_t NowMs() { return std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::system_clock::now().time_since_epoch()).count(); }

		struct VoiceSink : RE::BSTEventSink<RE::TESSpellCastEvent>, RE::BSTEventSink<RE::TESMagicEffectApplyEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESSpellCastEvent* e, RE::BSTEventSource<RE::TESSpellCastEvent>*) override
			{
				auto* player = RE::PlayerCharacter::GetSingleton();
				if (e && e->object && e->object.get() == player) {
					auto* spell = RE::TESForm::LookupByID<RE::MagicItem>(e->spell);
					if (spell && spell->GetSpellType() == RE::MagicSystem::SpellType::kVoicePower) {
						auto* sel = player->GetActorRuntimeData().selectedPower;
						std::scoped_lock l(g_voice.lock);
						g_voice.castAt = NowMs();
						g_voice.castSpell = e->spell;
						g_voice.castShout = sel ? sel->GetFormID() : 0;
						++g_voice.casts;
					}
				}
				return RE::BSEventNotifyControl::kContinue;
			}

			RE::BSEventNotifyControl ProcessEvent(const RE::TESMagicEffectApplyEvent* e, RE::BSTEventSource<RE::TESMagicEffectApplyEvent>*) override
			{
				if (e && e->caster && e->target && e->caster.get() == RE::PlayerCharacter::GetSingleton()) {
					std::scoped_lock l(g_voice.lock);
					g_voice.applied.emplace_back(NowMs(), e->target->GetFormID(), e->target->GetName() ? e->target->GetName() : "", e->magicEffect);
					while (g_voice.applied.size() > 32) {
						g_voice.applied.pop_front();
					}
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};
		VoiceSink g_voiceSink;

		void InstallVoiceSinks()
		{
			if (auto* src = RE::ScriptEventSourceHolder::GetSingleton()) {
				src->AddEventSink<RE::TESSpellCastEvent>(static_cast<RE::BSTEventSink<RE::TESSpellCastEvent>*>(&g_voiceSink));
				src->AddEventSink<RE::TESMagicEffectApplyEvent>(static_cast<RE::BSTEventSink<RE::TESMagicEffectApplyEvent>*>(&g_voiceSink));
			}
		}

		// "shout": {"equipped":"<form id>"|null, "name", "words":[known, unlocked, of], "recovery": seconds left, "lastCast": ms|0,
		// "lastSpell", "lastShout", "casts": voice spells cast since the game started, "hits":[{"id","name","effect"}] (landed within 2 s of the last cast)}
		std::string Shout(RE::PlayerCharacter* a_player)
		{
			auto*       sel = a_player->GetActorRuntimeData().selectedPower;
			std::string equipped = "null";
			std::string name = "\"\"";
			int         known = 0, unlocked = 0, of = 0;
			if (sel) {
				equipped = std::format("\"{:08X}\"", sel->GetFormID());
				name = Json(sel->GetName());
				if (const auto* sh = sel->As<RE::TESShout>()) {
					for (const auto& v : sh->variations) {
						if (v.word) {
							++of;
							known += (v.word->GetFormFlags() & (1u << 6)) != 0;     // (TESForm kKnown: learned from a word wall)
							unlocked += (v.word->GetFormFlags() & (1u << 7)) != 0;  // (the dragon soul spent; best effort)
						}
					}
				}
			}
			auto*       proc = a_player->GetActorRuntimeData().currentProcess;
			const float recovery = proc ? proc->GetVoiceRecoveryTime() : 0.0f;
			std::scoped_lock l(g_voice.lock);
			std::string      hits;
			for (const auto& [ms, id, nm, fx] : g_voice.applied) {
				if (g_voice.castAt && ms >= g_voice.castAt - 500 && ms <= g_voice.castAt + 2000) {
					hits += std::format("{}{{\"id\":\"{:08X}\",\"name\":{},\"effect\":\"{:08X}\"}}", hits.empty() ? "" : ",", id, Json(nm), fx);
				}
			}
			return std::format("{{\"equipped\":{},\"name\":{},\"words\":[{},{},{}],\"recovery\":{:.2f},\"lastCast\":{},\"lastSpell\":\"{:08X}\",\"lastShout\":\"{:08X}\",\"casts\":{},\"hits\":[{}]}}",
				equipped, name, known, unlocked, of, recovery, g_voice.castAt, g_voice.castSpell, g_voice.castShout, g_voice.casts, hits);
		}

		// A thing the crosshair is on that belongs to someone else (the "Steal" prompt: an inn's bread, a shopkeeper's wares): taking or using it
		// is a theft. A person is not an owned item; the player's own, and a faction the player is in, are not someone else's.
		bool OwnedByOther(RE::PlayerCharacter* a_player, RE::TESObjectREFR* a_ref)
		{
			if (!a_player || !a_ref || a_ref->As<RE::Actor>()) {
				return false;
			}
			auto* owner = a_ref->extraList.GetOwner();
			if (!owner || owner->GetFormID() == 0x7 || owner == a_player->GetActorBase()) {
				return false;
			}
			if (auto* faction = owner->As<RE::TESFaction>()) {
				return !a_player->IsInFaction(faction);
			}
			return true;
		}

		// The newest snapshot, composed on the main thread (its engine reads), written to the file by the eyes thread.
		std::mutex  g_snapLock;
		std::string g_snap;

		void Compose()
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (!player || !player->Is3DLoaded()) {
				return;
			}
			const auto* cell = player->GetParentCell();
			const auto* crosshair = RE::CrosshairPickData::GetSingleton();
			// "aimed": what a press of the use button would activate. In VR with motion controllers the game picks per device
			// (CrosshairPickData target[0] left wand, [1] right wand, [2] HMD) and ActivateHandler (+0x72FF80) activates
			// the pressing hand's own pick; with bActivateWithBothWands=0 only the main hand's press counts, so the use is
			// the main hand's pick (player+0x6D4: 1 = right). GetActiveTarget() returns the left wand's first, which is
			// not what A on the right activates (docs/re/INTERACTION.md). "aimedBy": each device's.
			RE::NiPointer<RE::TESObjectREFR> aimed;
			std::string                      aimedBy = "{}";
			if (crosshair && REL::Module::IsVR()) {
				const auto main = *reinterpret_cast<const std::uint32_t*>(reinterpret_cast<const std::uint8_t*>(player) + 0x6D4);
				aimed = crosshair->target[main == 0 ? 0 : 1].get();
				auto nm = [&](int d) { auto r = crosshair->target[d].get(); return Json(r ? r->GetName() : ""); };
				aimedBy = std::format("{{\"left\":{},\"right\":{},\"hmd\":{}}}", nm(0), nm(1), nm(2));
			} else if (crosshair) {
				aimed = crosshair->GetActiveTarget().get();
			}
			const std::string aimedId = std::format("{:08X}", aimed ? aimed->GetFormID() : 0u);
			const bool        aimedOwned = OwnedByOther(player, aimed.get());
			auto        json = std::format(
                "{{\"t\":{},\"pos\":{},\"heading\":{:.3f},\"facing\":{:.3f},\"cell\":{},\"cellId\":\"{:08X}\",\"world\":\"{:X}\",\"combat\":{},\"dead\":{},\"knock\":{},\"weaponDrawn\":{},\"menus\":{},\"lines\":{},\"topics\":{},\"aimed\":{},\"aimedBy\":{},\"aimedId\":\"{}\",\"aimedOwned\":{},\"markers\":{},\"noalias\":{},\"people\":{},\"doors\":{},\"stages\":{},\"canMove\":{},\"calls\":{},\"coop\":{},\"shout\":{},\"lockpick\":{},\"gym\":{},\"loadout\":{},\"traps\":{},\"swings\":{},\"behind\":{},\"coming\":{},\"gales\":{},\"srvp\":{},\"me\":{},\"greeted\":\"{:08X}\"}}\n",
                std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::system_clock::now().time_since_epoch()).count(), Point(player->GetPosition()),
                // "heading": where the stick walks (WalkHeading); "facing": the body's (GetAngleZ, the trace's yaw), the axis of a melee
                // swing's cone: the gym's when_aimed judges its sweep on it (gym_run.py aim_block, r766)
                WalkHeading(player), player->GetAngleZ(), Json(cell ? cell->GetName() : ""), cell ? cell->GetFormID() : 0,
                player->GetWorldspace() ? player->GetWorldspace()->GetFormID() : 0, player->IsInCombat(), player->IsDead(), static_cast<int>(player->AsActorState()->GetKnockState()), player->AsActorState()->IsWeaponDrawn(),
                Menus(), Lines(), Topics(player), Json(aimed ? aimed->GetName() : ""), aimedBy, aimedId, aimedOwned, Markers(player), NoAlias(player), People(player), Doors(player), Stages(),
                quests::MovementEnabled(), party::HeardJson(), coop::StateJson(), Shout(player), gym::LockpickJson(), gym::Json(), loadouts::Json(), statepipe::TrapsJson(), Swings(player), doors::BehindJson(), quests::ComingJson(), Gales(), ServerPlaces(), Json(player->GetName()), shieldkin::talk::GreetedBy());
			std::scoped_lock l(g_snapLock);
			g_snap = std::move(json);
		}

		// The eyes thread: the file I/O stays off the main thread.
		void WriteSnap(const std::string& a_path)
		{
			std::string json;
			{
				std::scoped_lock l(g_snapLock);
				json.swap(g_snap);
			}
			if (json.empty()) {
				return;
			}
			const std::string tmp = a_path + ".tmp";
			{
				std::ofstream(tmp, std::ios::trunc) << json;
			}
			std::error_code ec;
			std::filesystem::rename(tmp, a_path, ec);
		}
	}

	void SelectLine(const std::string& a_menu, int a_index)
	{
		SKSE::GetTaskInterface()->AddUITask([a_menu, a_index] { mainthread::Probe("eyes.SelectLine (UI task)"); DoSelectLine(a_menu, a_index); });
	}

	void SelectItem(const std::string& a_menu, std::uint32_t a_base)
	{
		SKSE::GetTaskInterface()->AddUITask([a_menu, a_base] { mainthread::Probe("eyes.SelectItem (UI task)"); DoSelectItem(a_menu, a_base); });
	}

	void InvokeMenu(const std::string& a_menu, const std::string& a_path, const std::vector<double>& a_args)
	{
		SKSE::GetTaskInterface()->AddUITask([a_menu, a_path, a_args] { mainthread::Probe("eyes.InvokeMenu (UI task)"); DoInvokeMenu(a_menu, a_path, a_args); });
	}

	void CallMenu(const std::string& a_menu, const std::string& a_callback, const std::vector<double>& a_args, int a_flag)
	{
		SKSE::GetTaskInterface()->AddUITask([a_menu, a_callback, a_args, a_flag] { mainthread::Probe("eyes.CallMenu (UI task)"); DoCallMenu(a_menu, a_callback, a_args, a_flag); });
	}

	void ActivateLine(const std::string& a_menu, int a_index, int a_how)
	{
		SKSE::GetTaskInterface()->AddUITask([a_menu, a_index, a_how] { mainthread::Probe("eyes.ActivateLine (UI task)"); DoActivateLine(a_menu, a_index, a_how); });
	}

	void Start()
	{
		const char* name = std::getenv("SHIELDKIN_NAME");
		const bool  wanted = (name && *name) || GetPrivateProfileIntA("Test", "Eyes", 0, "Data/SKSE/Plugins/ShieldKin.ini") != 0;
		if (!wanted) {
			return;
		}
		const std::string path = name && *name ? std::format("Data/SKSE/Plugins/ShieldKin-eyes-{}.json", name) : "Data/SKSE/Plugins/ShieldKin-eyes.json";
		logger::info("eyes: what this player sees goes to {}", path);
		InstallVoiceSinks();
		gym::Start();
		std::thread([path] {
			for (;;) {
				std::this_thread::sleep_for(std::chrono::milliseconds(200));
				SKSE::GetTaskInterface()->AddUITask([] {
					mainthread::Probe("eyes.RefreshSel (UI task)");
					try {
						RefreshSel();
					} catch (...) {
					}
				});
				// the snapshot reads the player, the menus and the people around: main-thread work (SKSE VR runs AddTask on a
				// BSJobs worker); the file written here is the one composed last
				WriteSnap(path);
				mainthread::PostLatest("eyes.Compose", mainthread::Kind::kRead, [] { Compose(); });
			}
		}).detach();
	}
}
