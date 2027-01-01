#include "Grudges.h"

#include "Avatars.h"
#include "Gates.h"
#include "Net.h"
#include "NewRun.h"
#include "Npcs.h"
#include "Replica.h"
#include "Spawns.h"
#include "Story.h"

#include "sk/net/Grudge.h"

#include <algorithm>
#include <chrono>
#include <cmath>
#include <deque>
#include <format>
#include <map>
#include <mutex>
#include <optional>
#include <set>
#include <unordered_map>
#include <vector>

namespace shieldkin::grudges
{
	namespace
	{
		namespace G = sk::net::grudge;
		using Clock = std::chrono::steady_clock;
		constexpr const char* kNs = "shieldkin.coop";

		// Vanilla records the in-fight adaptation uses (Skyrim.esm): the same ones the server's catalog lists for a survivor's return.
		constexpr RE::FormID kWardLesser = 0x00013018, kResistFire25 = 0x00039B4A, kResistFrost25 = 0x00039B8A, kResistShock25 = 0x00039BE1, kIronShield = 0x00012EB6;
		// Location keywords (Skyrim.esm): where an ambush never goes. A city, a town, a settlement, an inn, a house or a farm, a temple, a castle, a guild.
		constexpr RE::FormID kTownKeywords[] = { 0x00013168, 0x00013166, 0x00013167, 0x00039793, 0x0001CB87, 0x0001CB85, 0x0001CB86, 0x000130DC, 0x0001CD56, 0x0001CD57, 0x0001CD5A,
			0x00018EF0, 0x000FC1A3, 0x00018EF1, 0x00018EF2 };
		constexpr float kSightClear = 1800.0f;  // an ambush is at least this far from every player
		constexpr auto  kReportAfter = std::chrono::seconds(25);

		std::mutex                    g_lock;
		std::deque<sk::net::ModEvent> g_inbox;  // from the net thread
		newrun::Owed g_newRun;  // (under g_lock; r1097) what only the game thread touches is dropped where the inbox is taken
		std::deque<std::string>       g_tags;   // from the cast sink
		Clock::time_point             g_nextBeat{}, g_nextArea{}, g_nextArmor{}, g_nextScan{}, g_lastTag{};
		std::string                   g_char;
		std::string                   g_area = "wild";
		std::uint64_t                 g_tacs = 0, g_survs = 0, g_hunts = 0, g_denied = 0, g_adapts = 0;

		// A console command on an actor, a few a frame (the engine's own AddItem / EquipItem / AddSpell / Cast, as Battle.cpp and Dm.cpp do it).
		std::deque<std::pair<RE::NiPointer<RE::TESObjectREFR>, std::string>> g_cmds;
		std::vector<std::pair<RE::NiPointer<RE::TESObjectREFR>, Clock::time_point>> g_deleteLater;

		void Queue(RE::TESObjectREFR* a_ref, std::string a_cmd) { g_cmds.emplace_back(RE::NiPointer<RE::TESObjectREFR>(a_ref), std::move(a_cmd)); }

		void Send(std::string_view a_name, const std::string& a_payload)
		{
			if (net::MyId() == 0) {
				return;
			}
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, kNs, std::string(a_name), a_payload };
			net::SendReliable(sk::net::Encode(m));
		}

		void Tac(const std::string& a_what)
		{
			Send("tac", a_what);
			++g_tacs;
		}

		void Hud(const std::string& a_text) { RE::SendHUDMessage::ShowHUDMessage(a_text.c_str()); }

		bool InWorld(RE::PlayerCharacter* a_player)
		{
			auto* ui = RE::UI::GetSingleton();
			return a_player && a_player->Is3DLoaded() && ui && !ui->IsMenuOpen(RE::MainMenu::MENU_NAME) && !ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME);
		}

		// ---- where the party is ----------------------------------------------------------------------------------------------

		// A story scene the party is in: one of a quest with a journal type (main quest, a guild's, a side quest, a Daedric one; Grants.cpp's
		// StoryQuest) that is playing with one of its actors (not a player) loaded within kSceneNear of this player. Ambient scenes always play
		// somewhere (the radiant, world-encounter and dialogue quests, type none or misc: batch-1112-0242), and so does some story scene: with
		// the journal-type rule alone every exterior of every gym scene in batch-1117-0225 still said 'scene' (Whiterun's road, Helgen, the
		// Throat of the World) and grudge-ambush never saw a hunt. A scene far from the party is not the party's: an ambush cannot spoil it.
		constexpr float kSceneNear = 4000.0f;
		std::set<RE::FormID> g_storyScenes;  // the playing story scenes last logged (a change is said once)

		bool SceneRunning(RE::PlayerCharacter* a_player)
		{
			auto* dh = RE::TESDataHandler::GetSingleton();
			if (!dh || !a_player) {
				return false;
			}
			const auto           at = a_player->GetPosition();
			const auto*          space = a_player->GetWorldspace();
			bool                 partys = false;  // (not `near`: windows.h defines it away)
			std::set<RE::FormID> playing;
			std::vector<std::string> said;
			for (auto* s : dh->GetFormArray<RE::BGSScene>()) {
				if (!s || !s->isPlaying || !s->parentQuest) {
					continue;
				}
				auto*      q = s->parentQuest;
				const auto type = q->GetType();
				if (type == RE::QUEST_DATA::Type::kNone || type == RE::QUEST_DATA::Type::kMiscellaneous) {
					continue;
				}
				playing.insert(s->GetFormID());
				float       best = -1.0f;
				std::string who;
				for (const auto alias : s->actors) {
					const auto ref = q->GetAliasedRef(alias).get();
					if (!ref || ref.get() == a_player || ref->IsDisabled() || !ref->Is3DLoaded() || ref->GetWorldspace() != space) {
						continue;
					}
					const float d = ref->GetPosition().GetDistance(at);
					if (best < 0.0f || d < best) {
						best = d;
						who = std::format("{:08X} {}", ref->GetFormID(), ref->GetName() ? ref->GetName() : "");
					}
				}
				const bool here = best >= 0.0f && best <= kSceneNear;
				partys = partys || here;
				said.push_back(std::format("{:08X} of quest {:08X} '{}' ({}): {}", s->GetFormID(), q->GetFormID(), q->GetName() ? q->GetName() : "", q->GetFormEditorID() ? q->GetFormEditorID() : "",
					here ? std::format("near ({} at {:.0f})", who, best) : best >= 0.0f ? std::format("far ({} at {:.0f})", who, best) : "none of its actors loaded here"));
			}
			if (playing != g_storyScenes) {
				g_storyScenes = playing;
				logger::info("grudges: {} story scene(s) playing{}", playing.size(), playing.empty() ? "" : ":");
				for (const auto& l : said) {
					logger::info("grudges:   scene {}", l);
				}
			}
			return partys;
		}

		bool TownLocation(RE::PlayerCharacter* a_player)
		{
			auto* loc = a_player->GetCurrentLocation();
			if (!loc) {
				return false;
			}
			for (RE::BGSLocation* l = loc; l; l = l->parentLoc) {  // (a location inside a town is the town's)
				for (const auto kw : kTownKeywords) {
					if (auto* k = RE::TESForm::LookupByID<RE::BGSKeyword>(kw); k && l->HasKeyword(k)) {
						return true;
					}
				}
			}
			return false;
		}

		// wild | town | interior | scene: the ground an ambush may or may not be on. Story scenes and towns are never ambushed.
		const char* AreaNow(RE::PlayerCharacter* a_player)
		{
			auto* cell = a_player->GetParentCell();
			if (!cell || cell->IsInteriorCell()) {
				return "interior";
			}
			if (SceneRunning(a_player)) {
				return "scene";
			}
			if (TownLocation(a_player)) {
				return "town";
			}
			return "wild";
		}

		// ---- the engine's ground and sight ------------------------------------------------------------------------------------

		RE::bhkWorld* WorldOf(RE::PlayerCharacter* a_player)
		{
			auto* cell = a_player ? a_player->GetParentCell() : nullptr;
			return cell ? cell->GetbhkWorld() : nullptr;
		}

		std::optional<float> GroundAt(RE::PlayerCharacter* a_player, float a_x, float a_y, float a_zNear)
		{
			auto* world = WorldOf(a_player);
			if (!world) {
				return std::nullopt;
			}
			RE::CFilter f{};
			a_player->GetCollisionFilterInfo(f);
			RE::bhkPickData pick;
			const float     s = RE::bhkWorld::GetWorldScale(), top = a_zNear + 1500.0f, len = 4000.0f;
			pick.rayInput.from = RE::hkVector4(a_x * s, a_y * s, top * s, 0.0f);
			pick.rayInput.to = RE::hkVector4(a_x * s, a_y * s, (top - len) * s, 0.0f);
			pick.rayInput.filterInfo.filter = (f.filter & 0xFFFF0000u) | static_cast<std::uint32_t>(RE::COL_LAYER::kLOS);
			{
				RE::BSReadLockGuard lock(world->worldLock);
				world->PickObject(pick);
			}
			if (!pick.rayOutput.HasHit()) {
				return std::nullopt;
			}
			return top - pick.rayOutput.hitFraction * len;
		}

		// Whether nothing blocks the line from one point to another (the terrain, a hill, a wall): then a person at the first would see the second.
		bool ClearLine(RE::PlayerCharacter* a_player, const RE::NiPoint3& a_from, const RE::NiPoint3& a_to)
		{
			auto* world = WorldOf(a_player);
			if (!world) {
				return false;
			}
			RE::CFilter f{};
			a_player->GetCollisionFilterInfo(f);
			RE::bhkPickData pick;
			const float     s = RE::bhkWorld::GetWorldScale();
			pick.rayInput.from = RE::hkVector4(a_from.x * s, a_from.y * s, a_from.z * s, 0.0f);
			pick.rayInput.to = RE::hkVector4(a_to.x * s, a_to.y * s, a_to.z * s, 0.0f);
			pick.rayInput.filterInfo.filter = (f.filter & 0xFFFF0000u) | static_cast<std::uint32_t>(RE::COL_LAYER::kLOS);
			{
				RE::BSReadLockGuard lock(world->worldLock);
				world->PickObject(pick);
			}
			return !pick.rayOutput.HasHit();
		}

		// ---- who may be remembered or adapted ---------------------------------------------------------------------------------

		bool IsSquadMember(RE::Actor* a);  // a member of a hunting party that is not its survivor: picked unmodified, never adapted, never remembered (defined below)

		// An ordinary hostile: not a player's body, not a teammate, not a summon, not essential or protected or unique, no crime faction (a guard, a citizen),
		// and filling no alias of a running quest (the Story Guardian's list). The server checks the base against the vanilla catalog as well.
		bool Eligible(RE::Actor* a)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (!a || !player || a == player || a->IsDead() || avatars::IsBody(a) || a->IsPlayerTeammate() || a->IsSummonedByPlayer() || !a->IsHostileToActor(player) ||
				a->GetCrimeFaction() || a->IsEssential() || a->IsProtected() || story::IsQuestActor(a->GetFormID())) {
				return false;
			}
			auto* base = a->GetActorBase();
			return base && !base->IsEssential() && !base->IsProtected() && !base->IsUnique() && !IsSquadMember(a);
		}

		bool IsAuthority(RE::Actor* a)
		{
			if (a->GetFormID() < 0xFF000000u) {
				return !npcs::IsReplica(a);
			}
			return spawns::NetIdOf(a) != 0 && !(gates::Get().puppetServerMade && npcs::IsServerDriven(a));  // (r1011: one the server drives is its own) a spawn we made (a replica of another game's is not ours to decide for)
		}

		// ---- the fight: what the party did to each foe, and what it does about it ---------------------------------------------------

		struct Foe
		{
			Clock::time_point last{};
			int               spell{}, fire{}, frost{}, shock{}, ranged{}, melee{}, sneak{};
			bool              ward{}, resFire{}, resFrost{}, resShock{}, shield{}, reported{};
			float             dist{};
		};
		std::unordered_map<RE::FormID, Foe> g_foes;

		const char* ElementOf(RE::TESForm* a_source)
		{
			auto* mi = a_source ? a_source->As<RE::MagicItem>() : nullptr;
			if (!mi) {
				return "";
			}
			for (auto* e : mi->effects) {
				auto* mgef = e ? e->baseEffect : nullptr;
				if (!mgef || !mgef->IsHostile()) {
					continue;
				}
				switch (mgef->data.resistVariable) {
				case RE::ActorValue::kResistFire: return "fire";
				case RE::ActorValue::kResistFrost: return "frost";
				case RE::ActorValue::kResistShock: return "shock";
				default: break;
				}
			}
			return "";
		}

		void Adapt(RE::Actor* a, Foe& f)
		{
			const auto id = a->GetFormID();
			const auto say = [&](const char* what) {
				++g_adapts;
				logger::info("grudges: {} ({:08X}) adapts: {} (spells {}, fire {}, frost {}, shock {}, arrows {}, melee {}, sneak {})", a->GetName(), id, what, f.spell, f.fire, f.frost, f.shock, f.ranged,
					f.melee, f.sneak);
			};
			// a ward against the mage who has hit it twice with spells; a resist potion for the element it was burned with; a shield against arrows
			if (!f.ward && f.spell >= 2) {
				f.ward = true;
				Queue(a, std::format("AddSpell {:08X}", kWardLesser));
				Queue(a, std::format("Cast {:08X} {:08X}", kWardLesser, id));
				say("a ward");
			}
			const struct { bool& done; int n; RE::FormID potion; const char* name; } res[] = { { f.resFire, f.fire, kResistFire25, "a Resist Fire potion" },
				{ f.resFrost, f.frost, kResistFrost25, "a Resist Frost potion" }, { f.resShock, f.shock, kResistShock25, "a Resist Shock potion" } };
			for (const auto& r : res) {
				if (!r.done && r.n >= 2) {
					r.done = true;
					Queue(a, std::format("AddItem {:08X} 1", r.potion));
					Queue(a, std::format("EquipItem {:08X}", r.potion));  // (an actor told to equip a potion drinks it)
					say(r.name);
				}
			}
			if (!f.shield && f.ranged >= 3) {
				f.shield = true;
				auto* right = a->GetEquippedObject(false);
				auto* weap = right ? right->As<RE::TESObjectWEAP>() : nullptr;
				if (!weap || (!weap->IsTwoHandedAxe() && !weap->IsTwoHandedSword() && !weap->IsBow() && !weap->IsCrossbow() && !weap->IsStaff())) {
					Queue(a, std::format("AddItem {:08X} 1", kIronShield));
					Queue(a, std::format("EquipItem {:08X}", kIronShield));
					say("a shield");
				}
			}
		}

		std::uint32_t FlagsFor(RE::Actor* a)
		{
			std::uint32_t fl = 0;
			if (a->GetFormID() < 0xFF000000u) {
				fl |= G::kPlaced;
			} else {
				fl |= G::kSpawn;
			}
			if (auto* cell = a->GetParentCell(); cell && !cell->IsInteriorCell()) {
				fl |= G::kExterior;
			}
			return fl;
		}

		// A foe the party hurt and that is still alive: after a while with no more blows, or far behind us, it survived the fight.
		void ScanFoes(RE::PlayerCharacter* p, Clock::time_point now)
		{
			const auto me = p->GetPosition();
			for (auto it = g_foes.begin(); it != g_foes.end();) {
				auto* a = RE::TESForm::LookupByID<RE::Actor>(it->first);
				if (!a || a->IsDead() || a->IsDeleted() || !a->Is3DLoaded()) {
					it = g_foes.erase(it);  // (dead: the server learns it through the kill line; unloaded: out of our sight)
					continue;
				}
				Foe& f = it->second;
				const auto pos = a->GetPosition();
				f.dist = std::sqrt((pos.x - me.x) * (pos.x - me.x) + (pos.y - me.y) * (pos.y - me.y));
				if (IsAuthority(a) && Eligible(a)) {
					Adapt(a, f);
				}
				if (!f.reported && now - f.last >= kReportAfter && Eligible(a) && (!a->IsInCombat() || f.dist > 2500.0f)) {
					f.reported = true;
					auto*       base = a->GetActorBase();
					const auto  maxHp = a->GetActorValueMax(RE::ActorValue::kHealth);
					const bool  fled = maxHp > 0.0f && a->AsActorValueOwner()->GetActorValue(RE::ActorValue::kHealth) < 0.4f * maxHp;
					const auto  space = replica::SpaceOf(a);
					const auto  netId = a->GetFormID() < 0xFF000000u ? 0u : spawns::AnyNetId(a);
					const auto  id = a->GetFormID() < 0xFF000000u ? a->GetFormID() : netId;
					if (base && id) {
						Send("surv", G::Surv(id, base->GetFormID(), a->GetLevel(), FlagsFor(a), pos.x, pos.y, pos.z, space, fled));
						++g_survs;
						logger::info("grudges: survivor {} ({:08X}, base {:08X}, level {}){}", a->GetName(), id, base->GetFormID(), a->GetLevel(), fled ? ", fled" : "");
					}
				}
				++it;
			}
		}

		// ---- spells, shouts and what is worn ----------------------------------------------------------------------------------------

		struct CastSink final : RE::BSTEventSink<RE::TESSpellCastEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESSpellCastEvent* a_e, RE::BSTEventSource<RE::TESSpellCastEvent>*) override
			{
				auto* player = RE::PlayerCharacter::GetSingleton();
				if (!a_e || !player || !a_e->object || a_e->object.get() != player || !gates::Get().grudges || net::MyId() == 0) {
					return RE::BSEventNotifyControl::kContinue;
				}
				auto* spell = RE::TESForm::LookupByID<RE::SpellItem>(a_e->spell);
				if (!spell) {
					return RE::BSEventNotifyControl::kContinue;
				}
				std::string tag;
				if (spell->GetSpellType() == RE::MagicSystem::SpellType::kVoicePower) {
					tag = "shout";
				} else if (spell->GetSpellType() == RE::MagicSystem::SpellType::kSpell) {
					const std::string el = ElementOf(spell);
					switch (spell->GetAssociatedSkill()) {
					case RE::ActorValue::kDestruction: tag = "school " + (el.empty() ? std::string("destr") : el); break;
					case RE::ActorValue::kConjuration: tag = "school conj"; break;
					case RE::ActorValue::kRestoration:
						tag = spell->GetDelivery() == RE::MagicSystem::Delivery::kSelf ? "heal" : "school resto";
						break;
					case RE::ActorValue::kAlteration: tag = "school alter"; break;
					case RE::ActorValue::kIllusion: tag = "school illus"; break;
					default: break;
					}
				}
				if (!tag.empty()) {
					std::scoped_lock l(g_lock);
					if (g_tags.size() < 32) {
						g_tags.push_back(tag);
					}
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};
		CastSink g_castSink;

		// ---- the hunt ------------------------------------------------------------------------------------------------------------

		struct Member
		{
			RE::FormID                       base{};
			std::uint32_t                    netId{};
			bool                             counter{};
			bool                             survivor{};
			RE::NiPointer<RE::TESObjectREFR> ref;
			std::vector<G::Counter>          counters;  // the survivor's own, applied when it meets the party
			bool                             applied{};
		};
		struct Active
		{
			std::uint32_t       id{};
			std::vector<Member> members;
			Clock::time_point   since{};
			bool                ended{};
			Clock::time_point   endedAt{};
		};
		std::optional<Active> g_active;           // a hunt we placed (the world host's game)
		std::optional<G::Roster> g_roster;        // a hunt we were told of (every game)
		std::set<std::uint32_t> g_seen;           // roster NetIds already logged as present
		Clock::time_point g_rosterAt{}, g_nextRoster{};

		bool IsSquadMember(RE::Actor* a)
		{
			if (!a) {
				return false;
			}
			const auto id = spawns::AnyNetId(a);
			if (!id) {
				return false;
			}
			if (g_roster) {
				for (std::size_t i = 1; i < g_roster->entries.size(); ++i) {  // (the survivor is first)
					if (g_roster->entries[i].netId == id) {
						return true;
					}
				}
			}
			if (g_active) {
				for (const auto& m : g_active->members) {
					if (!m.survivor && m.netId == id) {
						return true;
					}
				}
			}
			return false;
		}

		void Deny(std::uint32_t a_id, const std::string& a_why)
		{
			++g_denied;
			Send("hunt_denied", std::format("{} {}", a_id, a_why));
			logger::info("grudges: hunt {} refused here: {}", a_id, a_why);
		}

		float Dist2(const RE::NiPoint3& a, float x, float y) { return (a.x - x) * (a.x - x) + (a.y - y) * (a.y - y); }

		void DoHunt(const G::Hunt& h, RE::PlayerCharacter* p)
		{
			if (!net::IsWorldHost()) {
				return Deny(h.id, "notHost");
			}
			if (!InWorld(p)) {
				return Deny(h.id, "world");
			}
			if (g_active && !g_active->ended) {
				return Deny(h.id, "busy");
			}
			const std::string area = AreaNow(p);
			if (area != "wild") {
				return Deny(h.id, area);
			}
			if (replica::SpaceOf(p) != h.space) {
				return Deny(h.id, "space");
			}
			// the server's point, then a few neighbours of it (open country is mostly in sight: this engine knows the hills and the trees, the server does not)
			std::vector<RE::NiPoint3> eyes{ p->GetPosition() };
			for (const auto& s : net::LastSeen()) {
				if (s.space == h.space && s.age <= 5.0) {
					eyes.push_back({ s.pos.x, s.pos.y, s.pos.z });
				}
			}
			std::string why = "noground";
			std::optional<RE::NiPoint3> chosen;
			static constexpr float kOff[][2] = { { 0, 0 }, { 500, 0 }, { -500, 0 }, { 0, 500 }, { 0, -500 }, { 1000, 0 }, { -1000, 0 }, { 0, 1000 }, { 0, -1000 }, { 1500, 600 }, { -1500, -600 } };
			for (const auto& off : kOff) {
				const float x = h.x + off[0], y = h.y + off[1];
				const auto  ground = GroundAt(p, x, y, h.z);
				if (!ground) {
					continue;
				}
				const RE::NiPoint3 c{ x, y, *ground + 8.0f };
				// out of reach and out of sight of every player (ours and the ones we see)
				bool tooNear = false, seen = false;
				for (const auto& e : eyes) {
					tooNear = tooNear || Dist2(e, c.x, c.y) < kSightClear * kSightClear;
				}
				if (tooNear) {
					why = "near";
					continue;
				}
				for (auto e : eyes) {
					e.z += 150.0f;
					seen = seen || ClearLine(p, e, { c.x, c.y, c.z + 130.0f });
				}
				if (seen) {
					why = "sight";
					continue;
				}
				chosen = c;
				break;
			}
			if (!chosen) {
				return Deny(h.id, why);
			}
			const RE::NiPoint3 at = *chosen;
			// place the survivor first, then the squad (unmodified), on a ring round the point
			Active act;
			act.id = h.id;
			act.since = Clock::now();
			const std::size_t n = 1 + h.members.size();
			std::vector<std::pair<std::uint32_t, std::uint32_t>> placed;
			auto make = [&](RE::FormID base, std::size_t k, bool counter, bool survivor) -> Member* {
				const float a = h.yaw + 2.0f * 3.14159265f * static_cast<float>(k) / static_cast<float>(n);
				const float r = k == 0 ? 0.0f : 140.0f;
				const float x = at.x + std::sin(a) * r, y = at.y + std::cos(a) * r;
				const auto  z = GroundAt(p, x, y, at.z).value_or(at.z);
				std::uint32_t netId = 0;
				auto*         actor = spawns::Create(base, RE::NiPoint3{ x, y, z + 4.0f }, h.yaw + 3.14159265f, netId);
				if (!actor || !netId) {
					return nullptr;
				}
				Member m;
				m.base = base;
				m.netId = netId;
				m.counter = counter;
				m.survivor = survivor;
				m.ref = RE::NiPointer<RE::TESObjectREFR>(actor);
				act.members.push_back(std::move(m));
				placed.emplace_back(netId, base);
				return &act.members.back();
			};
			Member* surv = make(h.survBase, 0, false, true);
			if (!surv) {
				for (auto& m : act.members) {  // (nothing half-placed)
					if (auto* a = m.ref ? m.ref->As<RE::Actor>() : nullptr) {
						a->Disable();
					}
				}
				return Deny(h.id, "spawn");
			}
			surv->counters = h.counters;
			if (auto* a = surv->ref->As<RE::Actor>()) {
				// more cautious, never stronger: a survivor that fled flees earlier (its own Confidence AV one step down per fight it ran from)
				if (h.cautious > 0 || h.fled) {
					auto* av = a->AsActorValueOwner();
					const float c = av->GetActorValue(RE::ActorValue::kConfidence);
					av->SetActorValue(RE::ActorValue::kConfidence, (std::max)(0.0f, c - static_cast<float>((std::max)(h.cautious, h.fled ? 1 : 0))));
				}
				for (const auto& c : h.counters) {
					if (c.kind == "shield") {
						auto* right = a->GetEquippedObject(false);
						auto* weap = right ? right->As<RE::TESObjectWEAP>() : nullptr;
						if (!weap || (!weap->IsTwoHandedAxe() && !weap->IsTwoHandedSword() && !weap->IsBow() && !weap->IsCrossbow() && !weap->IsStaff())) {
							Queue(a, std::format("AddItem {:08X} 1", c.form));
							Queue(a, std::format("EquipItem {:08X}", c.form));  // visible from afar: a shield on the arm
						}
					} else if (c.kind == "ward" || c.kind == "detect") {
						Queue(a, std::format("AddSpell {:08X}", c.form));
					} else if (c.kind == "res") {
						Queue(a, std::format("AddItem {:08X} 1", c.form));  // (drunk when it meets the party)
					}
				}
				Queue(a, "StartCombat 00000014");  // it hunts the party (the host's own player: never a body)
			}
			std::size_t k = 1;
			for (const auto& m : h.members) {
				if (auto* mm = make(m.base, k++, m.counter, false); mm && mm->ref) {
					Queue(mm->ref.get(), "StartCombat 00000014");
				}
			}
			Send("hunt_placed", G::Placed(h.id, placed));
			++g_hunts;
			logger::info("grudges: hunt {} placed {} of {} at ({:.0f}, {:.0f}, {:.0f}), band {}", h.id, placed.size(), n, at.x, at.y, at.z, h.band);
			g_active = std::move(act);
		}

		void Retire(Member& m)
		{
			auto* a = m.ref ? m.ref->As<RE::Actor>() : nullptr;
			if (!a) {
				return;
			}
			if (!a->IsDead()) {
				spawns::Retire(a);  // tells the others to take their copy away
				a->Disable();
				g_deleteLater.emplace_back(m.ref, Clock::now() + std::chrono::seconds(5));
			}
			m.ref.reset();
		}

		void UpdateHunt(RE::PlayerCharacter* p, Clock::time_point now)
		{
			if (!g_active) {
				return;
			}
			auto& act = *g_active;
			const auto me = p->GetPosition();
			// the survivor meets the party: drink what it carries for the element, raise the ward, cast Detect Life (vanilla, from its own list)
			for (auto& m : act.members) {
				auto* a = m.ref ? m.ref->As<RE::Actor>() : nullptr;
				if (!a || a->IsDead() || !m.survivor || m.applied) {
					continue;
				}
				if (a->IsInCombat() && Dist2(a->GetPosition(), me.x, me.y) < 1600.0f * 1600.0f) {
					m.applied = true;
					for (const auto& c : m.counters) {
						if (c.kind == "res") {
							Queue(a, std::format("EquipItem {:08X}", c.form));
						} else if (c.kind == "ward" || c.kind == "detect") {
							Queue(a, std::format("Cast {:08X} {:08X}", c.form, a->GetFormID()));
						}
					}
					logger::info("grudges: {} ({:08X}) meets the party with {} counters", a->GetName(), m.netId, m.counters.size());
				}
			}
			if (!act.ended) {
				return;
			}
			// the hunt is over: what is still alive and out of sight goes; what is fighting stays until it is done (3 minutes at most)
			bool any = false;
			for (auto& m : act.members) {
				auto* a = m.ref ? m.ref->As<RE::Actor>() : nullptr;
				if (!a) {
					continue;
				}
				const bool closeBy = Dist2(a->GetPosition(), me.x, me.y) < 3500.0f * 3500.0f;
				if (a->IsDead() || ((!closeBy || now - act.endedAt > std::chrono::minutes(3)) && !a->IsInCombat()) || now - act.endedAt > std::chrono::minutes(3)) {
					Retire(m);
				} else {
					any = true;
				}
			}
			if (!any) {
				logger::info("grudges: hunt {} dissolved", act.id);
				g_active.reset();
			}
		}

		void Handle(const sk::net::ModEvent& m, RE::PlayerCharacter* p)
		{
			if (m.name == "hunt") {
				if (const auto h = G::ParseHunt(m.payload)) {
					logger::info("grudges: hunt {} asked of us: survivor base {:08X}{}, {} squad members, {} counters, band {}, area {}", h->id, h->survBase, h->fled ? " (fled before)" : "", h->members.size(),
						h->counters.size(), h->band, g_area);
					DoHunt(*h, p);
				} else {
					logger::warn("grudges: a hunt line that does not parse: {}", m.payload.substr(0, 160));
				}
			} else if (m.name == "hunt_roster") {
				if (const auto r = G::ParseRoster(m.payload)) {
					if (!g_roster || g_roster->hunt != r->hunt) {
						g_seen.clear();
						g_rosterAt = Clock::now();
						Hud("Armed folk are waiting ahead. One of them has met you before.");  // the telegraph: a note, then their own voices and gear
						logger::info("grudges: roster {} ({} actors): {}", r->hunt, r->entries.size(), m.payload.substr(0, 400));
					}
					g_roster = *r;
				}
			} else if (m.name == "hunt_end") {
				const auto id = static_cast<std::uint32_t>(std::strtoul(m.payload.c_str(), nullptr, 10));
				if (g_roster && g_roster->hunt == id) {
					g_roster.reset();
				}
				if (g_active && g_active->id == id && !g_active->ended) {
					g_active->ended = true;
					g_active->endedAt = Clock::now();
				}
				logger::info("grudges: hunt {} ends", id);
			}
		}

		// each member the roster names, as it appears in this game: logged once (the gym compares the games)
		void WatchRoster()
		{
			if (!g_roster) {
				return;
			}
			for (const auto& e : g_roster->entries) {
				if (g_seen.contains(e.netId)) {
					continue;
				}
				auto* a = spawns::Lookup(e.netId);
				if (!a) {
					continue;
				}
				g_seen.insert(e.netId);
				auto*      cell = a->GetParentCell();
				const bool interior = cell && cell->IsInteriorCell();
				logger::info("grudges: member {:08X} base {:08X} present: {} level {} {} interior={} story={}", e.netId, e.base, a->GetName(), a->GetLevel(), e.counter ? "counter" : "ordinary",
					interior ? 1 : 0, story::IsQuestActor(a->GetFormID()) ? 1 : 0);
			}
		}
	}

	void Install()
	{
		if (!gates::Get().grudges) {
			return;
		}
		if (auto* src = RE::ScriptEventSourceHolder::GetSingleton()) {
			src->AddEventSink<RE::TESSpellCastEvent>(&g_castSink);
		}
		logger::info("grudges: on (the tactics go to the server; survivors are remembered)");
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h)
	{
		std::scoped_lock l(g_lock);
		const auto n = g_inbox.size();
		g_inbox.clear();
		g_newRun.Set();
		return n;
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (!gates::Get().grudges || a_event.ns != kNs || (a_event.name != "hunt" && a_event.name != "hunt_roster" && a_event.name != "hunt_end")) {
			return;
		}
		std::scoped_lock l(g_lock);
		g_inbox.push_back(a_event);
	}

	void OnOurBlow(RE::Actor* a_target, const RE::TESHitEvent* a_e)
	{
		if (!gates::Get().grudges || !a_target || !a_e || net::MyId() == 0 || !Eligible(a_target)) {
			return;
		}
		Foe& f = g_foes[a_target->GetFormID()];
		f.last = Clock::now();
		f.reported = false;
		using F = RE::TESHitEvent::Flag;
		auto* src = a_e->source ? RE::TESForm::LookupByID(a_e->source) : nullptr;
		if (src && (src->As<RE::SpellItem>() || src->As<RE::EnchantmentItem>())) {
			++f.spell;
			const std::string el = ElementOf(src);
			f.fire += el == "fire";
			f.frost += el == "frost";
			f.shock += el == "shock";
		} else if (a_e->projectile || (src && src->As<RE::TESObjectWEAP>() && (src->As<RE::TESObjectWEAP>()->IsBow() || src->As<RE::TESObjectWEAP>()->IsCrossbow()))) {
			++f.ranged;
		} else {
			++f.melee;
		}
		f.sneak += a_e->flags.any(F::kSneakAttack);
	}

	void OnMateBlow(RE::Actor* a_target, char a_kind)
	{
		if (!gates::Get().grudges || !a_target || !Eligible(a_target)) {
			return;
		}
		Foe& f = g_foes[a_target->GetFormID()];
		f.last = Clock::now();
		f.reported = false;
		(a_kind == 's' ? f.spell : a_kind == 'r' ? f.ranged : f.melee) += 1;
	}

	void Update()
	{
		if (!gates::Get().grudges) {
			return;
		}
		auto* player = RE::PlayerCharacter::GetSingleton();
		if (!player || !player->Is3DLoaded() || net::MyId() == 0) {
			return;
		}
		const auto now = Clock::now();
		std::deque<sk::net::ModEvent> in;
		std::deque<std::string>       tags;
		{
			std::scoped_lock l(g_lock);
			in.swap(g_inbox);
			if (g_newRun.Take()) {
				newrun::Dropped("grudges", g_roster ? 1 : 0);
				g_roster.reset(), g_seen.clear();
				if (g_active && !g_active->ended) {
					g_active->ended = true, g_active->endedAt = Clock::now();  // (as the server's hunt_end)
				}
			}
			tags.swap(g_tags);
		}
		for (const auto& m : in) {
			Handle(m, player);
		}
		if (!InWorld(player)) {
			return;
		}
		// what the party does, as the server's profile wants it (the hits themselves reach the server through the hit relay)
		if (!tags.empty() && now - g_lastTag >= std::chrono::milliseconds(120)) {
			g_lastTag = now;
			Tac(tags.front());  // (at most a few a second; the server rate-limits as well)
		}
		if (now >= g_nextBeat) {
			g_nextBeat = now + std::chrono::seconds(5);
			const std::string name = player->GetName() ? player->GetName() : "";
			if (!name.empty() && name != g_char) {
				g_char = name;
				Tac("char " + name);
			}
			Tac(std::format("level {}", player->GetLevel()));
			if (auto* cal = RE::Calendar::GetSingleton()) {
				Tac(std::format("day {:.3f}", cal->GetDaysPassed()));
			}
		}
		if (now >= g_nextArea) {
			g_nextArea = now + std::chrono::seconds(2);
			const std::string before = g_area;
			g_area = AreaNow(player);
			if (g_area != before) {
				auto* loc = player->GetCurrentLocation();
				logger::info("grudges: the party's ground is now '{}' (was '{}'; location {})", g_area, before, loc ? loc->GetName() : "none");
			}
			Tac("area " + g_area);
		}
		if (now >= g_nextArmor && player->IsInCombat()) {
			g_nextArmor = now + std::chrono::seconds(15);
			auto* body = player->GetWornArmor(RE::BGSBipedObjectForm::BipedObjectSlot::kBody);
			const char* kind = !body ? "none" : body->GetArmorType() == RE::BGSBipedObjectForm::ArmorType::kHeavyArmor ? "heavy" : body->GetArmorType() == RE::BGSBipedObjectForm::ArmorType::kLightArmor ? "light" : "none";
			Tac(std::string("armor ") + kind);
		}
		if (now >= g_nextScan) {
			g_nextScan = now + std::chrono::seconds(1);
			ScanFoes(player, now);
			WatchRoster();
		}
		UpdateHunt(player, now);
		for (int i = 0; i < 3 && !g_cmds.empty(); ++i) {
			auto [ref, cmd] = std::move(g_cmds.front());
			g_cmds.pop_front();
			if (ref && !ref->IsDeleted()) {
				replica::RunOn(ref.get(), cmd);
			}
		}
		std::erase_if(g_deleteLater, [&](auto& pr) {
			if (now < pr.second) {
				return false;
			}
			if (pr.first && !pr.first->IsDeleted()) {
				pr.first->SetDelete(true);
			}
			return true;
		});
	}

	std::string Summary()
	{
		return std::format("grudges: {} tac lines, {} survivors reported, {} hunts placed here, {} refused, {} adaptations; area {}; hunt {}; roster {}", g_tacs, g_survs, g_hunts, g_denied, g_adapts,
			g_area, g_active ? std::to_string(g_active->id) : "none", g_roster ? std::to_string(g_roster->hunt) : "none");
	}

	bool Command(const std::string& a_cmd)
	{
		if (a_cmd != "!grudge") {
			return false;
		}
		logger::info("console: {}", Summary());
		return true;
	}
}
