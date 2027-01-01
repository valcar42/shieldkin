#include "Battle.h"

#include "Net.h"
#include "Replica.h"
#include "Spawns.h"

#include <deque>
#include <random>
#include <sstream>
#include <vector>

namespace shieldkin::battle
{
	namespace
	{
		// Vanilla records (Skyrim.esm). Two clans that look nothing alike: mixed races, unique kits,
		// master-level magic, war-beasts and a dragon each.
		constexpr RE::FormID kIronFighters[] = { 0x0003DEED, 0x0003DEEE, 0x0003DEEF, 0x0003DEE9, 0x0003DE99, 0x0003DE98, 0x0003DE96, 0x0003DE75,
			0x0003DE74, 0x0003DE73, 0x0003DE5C, 0x0003DEE8 };  // Nord/Orc/Redguard/Imperial, M+F: bosses, tanks, berserkers
		constexpr RE::FormID kIronCasters[] = { 0x001091C4, 0x001091BE, 0x001091BF };  // High Elf storm, fire; Dark Elf fire
		constexpr RE::FormID kWardenFighters[] = { 0x000C3CA4, 0x0009A54D, 0x0003DEEB, 0x0003DE9A, 0x0003DE76, 0x0003DE5D, 0x00037C33,
			0x00037C31, 0x00037C2F, 0x0003DE97 };  // Khajiit/Redguard/Nord/Imperial, many F: duelists, archers
		constexpr RE::FormID kWardenCasters[] = { 0x000C3CA3, 0x00039D45, 0x00039D44, 0x001091C0 };  // Argonian, Breton M/F, ice warlock

		// Kits (cuirass, helmet, gauntlets, boots, weapon[, shield])
		struct Kit
		{
			RE::FormID cuirass, helmet, gauntlets, boots, shield;
		};
		constexpr Kit kHeavy[] = { { 0x0001396B, 0x0001396D, 0x0001396C, 0x0001396A, 0x0001396E }, { 0x00013961, 0x00013963, 0x00013962, 0x00013960, 0x00013964 },
			{ 0x00013966, 0x00013969, 0x00013967, 0x00013965, 0x00013968 }, { 0x0001394D, 0x0001394F, 0x0001394E, 0x0001394C, 0x00013950 },
			{ 0x00013957, 0x00013959, 0x00013958, 0x00013956, 0x00013946 } };  // Daedric, Ebony, Dragonplate, Dwarven, Orcish
		constexpr Kit kLight[] = { { 0x00013939, 0x0001393B, 0x0001393A, 0x00013938, 0x0001393C }, { 0x000896A3, 0x0001391D, 0x0001391C, 0x0001391A, 0x0001391E },
			{ 0x0001393E, 0x00013940, 0x0001393F, 0x0001393D, 0x00013941 }, { 0x000483C2, 0x000487D8, 0x000487D1, 0x000483C1, 0 },
			{ 0x000B83CB, 0, 0x000B83CF, 0x000B83CD, 0x0005C06C } };  // Glass, Elven, Dragonscale, Nightingale, Falmer
		constexpr RE::FormID kHeavyWeapons[] = { 0x000139B7, 0x000139B4, 0x000139BA, 0x000139AF, 0x000139AC, 0x000139B2, 0x0001398F, 0x00013997, 0x000139B9, 0x000139B1 };
		constexpr RE::FormID kLightWeapons[] = { 0x000139A9, 0x000139A5, 0x000139A1, 0x0001399D, 0x000139B5, 0x000139AD, 0x000139A3, 0x0001399B, 0x000139A7 };
		constexpr RE::FormID kSpells[] = { 0x0007A82B, 0x0007E8E4, 0x0007E8E5, 0x00045F9D, 0x0010F7ED, 0x0010F7EC, 0x0010F7EE, 0x0001C789 };  // Fire Storm, Blizzard, Lightning Storm, Chain Lightning, Incinerate, Icy Spear, Thunderbolt, Fireball
		// Conjuration (atronachs, Dremora Lord) is excluded for now: an expiring summon left a combat
		// mage's target without an AI process -> crash in CombatMagicCaster::CheckTargetValid (2026-10-21).

		// War-beasts and dragons
		constexpr RE::FormID kIronBeasts[] = { 0x00030437, 0x00023AB4, 0x00023AB4, 0x00023A8A, 0x00023A8A };  // giant, mammoths, bears
		constexpr RE::FormID kWardenBeasts[] = { 0x00023AB5, 0x00023AB5, 0x00023AB5, 0x00023ABA, 0x00023ABA };  // sabre cats, trolls
		constexpr RE::FormID kIronDragon = 0x0001CA03, kWardenDragon = 0x000F80FA;  // fire, frost
		constexpr RE::FormID kSideFaction[] = { 0x0002BF9A, 0x0002BF9B };  // reused purely as side tags (CW Imperial / Sons factions)

		// Per-unit console work is queued and drained a few per frame (no hitch on staging).
		std::deque<std::pair<RE::NiPointer<RE::TESObjectREFR>, std::string>> g_queue;
		std::mt19937 g_rng{ 2026 };

		template <class T, std::size_t N>
		T Pick(const T (&a_list)[N])
		{
			return a_list[std::uniform_int_distribution<std::size_t>(0, N - 1)(g_rng)];
		}

		void Queue(RE::Actor* a_actor, std::string a_cmd)
		{
			g_queue.emplace_back(RE::NiPointer<RE::TESObjectREFR>(a_actor), std::move(a_cmd));
		}

		std::vector<std::uint32_t> Outfit(RE::Actor* a_actor, int a_side, bool a_caster)
		{
			std::vector<std::uint32_t> kitItems;
			const Kit&       kit = a_side == 0 ? Pick(kHeavy) : Pick(kLight);
			const RE::FormID weapon = a_side == 0 ? Pick(kHeavyWeapons) : Pick(kLightWeapons);
			for (RE::FormID item : { kit.cuirass, kit.helmet, kit.gauntlets, kit.boots, a_caster ? 0u : weapon }) {
				if (item) {
					Queue(a_actor, std::format("AddItem {:08X} 1", item));
					Queue(a_actor, std::format("EquipItem {:08X}", item));
					kitItems.push_back(item);
				}
			}
			if (a_caster) {
				for (int i = 0; i < 4; ++i) {
					Queue(a_actor, std::format("AddSpell {:08X}", Pick(kSpells)));
				}
				Queue(a_actor, "SetAV Magicka 3000");
				Queue(a_actor, "SetAV Destruction 100");
				Queue(a_actor, "SetAV Conjuration 100");
			}
			return kitItems;
		}

		// Clan membership: drop the base record's factions (they'd make both clans bandits, i.e.
		// allies) and tag the unit with its side.
		void Enlist(RE::Actor* a_actor, int a_side)
		{
			Queue(a_actor, "RemoveFromAllFactions");
			Queue(a_actor, std::format("AddToFaction {:08X} 0", kSideFaction[a_side]));
		}

		struct Unit
		{
			RE::NiPointer<RE::TESObjectREFR> ref;
			int                              side;  // 0 clan A, 1 clan B, 2 animal
		};

		std::vector<Unit>                     g_units;
		std::chrono::steady_clock::time_point g_started, g_nextReport;
		float                                 g_maxDelta = 0.0f, g_sumDelta = 0.0f;
		std::uint32_t                         g_frames = 0;
		bool                                  g_announcedEnd = false;

		RE::Actor* Spawn(RE::FormID a_base, const RE::NiPoint3& a_pos, float a_yaw)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* base = RE::TESForm::LookupByID<RE::TESNPC>(a_base);
			if (!player || !base) {
				return nullptr;
			}
			auto ref = player->PlaceObjectAtMe(base, false);
			auto* actor = ref ? ref->As<RE::Actor>() : nullptr;
			if (!actor) {
				return nullptr;
			}
			actor->SetPosition(a_pos, true);
			actor->SetAngle(RE::NiPoint3{ 0.0f, 0.0f, a_yaw });
			return actor;
		}

		// Deleting an actor while the engine's task pool still holds work for it (our AddItem/EquipItem
		// queue equip tasks) crashes in TESObjectREFR::Enable -> Actor::CalcEquippedWeight (seen
		// 2026-10-21). Disable now (gone from view), delete once the task pool has drained.
		std::vector<std::pair<RE::NiPointer<RE::TESObjectREFR>, std::chrono::steady_clock::time_point>> g_pendingDelete;

		void Clear()
		{
			const auto when = std::chrono::steady_clock::now() + std::chrono::seconds(5);
			for (auto& u : g_units) {
				if (u.ref && !u.ref->IsDeleted()) {
					if (auto* a = u.ref->As<RE::Actor>()) {
						spawns::Retire(a);
					}
					u.ref->Disable();
					g_pendingDelete.emplace_back(u.ref, when);
				}
			}
			g_queue.clear();
			logger::info("battle: cleared {} units", g_units.size());
			g_units.clear();
		}

		void Stage(int a_perSide, int a_animals)
		{
			Clear();
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (!player) {
				return;
			}
			// Formation frame from the player's heading (Skyrim: forward = (sin h, cos h), right = (cos h, -sin h)).
			const float        h = player->GetAngleZ();
			const RE::NiPoint3 fwd{ std::sin(h), std::cos(h), 0.0f }, right{ std::cos(h), -std::sin(h), 0.0f };
			const RE::NiPoint3 field = player->GetPosition() + fwd * 1100.0f;  // ~16 m ahead, both lines inside the view
			constexpr int      kRow = 5;
			std::vector<RE::Actor*> sideA, sideB;
			for (int side = 0; side < 2; ++side) {
				const float dir = side == 0 ? -1.0f : 1.0f;                // Iron Host left, Glass Wardens right
				const float face = side == 0 ? h + 1.5708f : h - 1.5708f;  // facing each other
				for (int i = 0; i < a_perSide; ++i) {
					const int          row = i / kRow, col = i % kRow;
					const RE::NiPoint3 pos = field + right * (dir * (350.0f + row * 90.0f)) + fwd * ((col - kRow / 2) * 110.0f);
					const bool         caster = i % 5 == 4;  // one in five is a battle-mage
					const RE::FormID   base = side == 0 ? (caster ? Pick(kIronCasters) : Pick(kIronFighters)) :
					                                      (caster ? Pick(kWardenCasters) : Pick(kWardenFighters));
					if (auto* a = Spawn(base, pos, face)) {
						g_units.push_back({ RE::NiPointer<RE::TESObjectREFR>(a), side });
						(side == 0 ? sideA : sideB).push_back(a);
						Enlist(a, side);
						spawns::Announce(a, base, Outfit(a, side, caster));  // replicated to every client (if connected)
					}
				}
				// War-beasts at the back of each line, a dragon overhead.
				const int beasts = (std::min)(a_animals, 5);
				for (int i = 0; i < beasts; ++i) {
					const RE::NiPoint3 pos = field + right * (dir * (900.0f + i * 120.0f)) + fwd * ((i - beasts / 2) * 200.0f);
					const RE::FormID beast = side == 0 ? kIronBeasts[i % 5] : kWardenBeasts[i % 5];
					if (auto* a = Spawn(beast, pos, face)) {
						g_units.push_back({ RE::NiPointer<RE::TESObjectREFR>(a), side });
						(side == 0 ? sideA : sideB).push_back(a);
						Enlist(a, side);
						spawns::Announce(a, beast, {});
					}
				}
				if (a_animals > 0) {
					const RE::NiPoint3 sky = field + right * (dir * 1500.0f) + RE::NiPoint3{ 0.0f, 0.0f, 1500.0f };
					const RE::FormID dragon = side == 0 ? kIronDragon : kWardenDragon;
					if (auto* d = Spawn(dragon, sky, face)) {
						g_units.push_back({ RE::NiPointer<RE::TESObjectREFR>(d), side });
						(side == 0 ? sideA : sideB).push_back(d);
						Enlist(d, side);
						spawns::Announce(d, dragon, {});
					}
				}
			}
			if (!sideA.empty() && !sideB.empty()) {
				Queue(RE::PlayerCharacter::GetSingleton(), std::format("SetEnemy {:08X} {:08X}", kSideFaction[0], kSideFaction[1]));
				Queue(RE::PlayerCharacter::GetSingleton(), std::format("SetEnemy {:08X} {:08X}", kSideFaction[1], kSideFaction[0]));
				for (std::size_t i = 0; i < sideA.size(); ++i) {
					Queue(sideA[i], std::format("StartCombat {:08X}", sideB[i % sideB.size()]->GetFormID()));
				}
				for (std::size_t i = 0; i < sideB.size(); ++i) {
					Queue(sideB[i], std::format("StartCombat {:08X}", sideA[i % sideA.size()]->GetFormID()));
				}
			}
			// The camera stays out of it: unkillable and unseen.
			Queue(RE::PlayerCharacter::GetSingleton(), "SetAV Invisibility 1");
			g_started = std::chrono::steady_clock::now();
			g_nextReport = g_started + std::chrono::seconds(5);
			g_maxDelta = g_sumDelta = 0.0f;
			g_frames = 0;
			g_announcedEnd = false;
			logger::info("battle: staged {} a side + war-beasts and dragons ({} units, {} setup commands queued)", a_perSide, g_units.size(), g_queue.size());
		}
	}

	bool Command(const std::string& a_cmd)
	{
		if (a_cmd.rfind("!battle", 0) != 0) {
			return false;
		}
		std::istringstream in(a_cmd.substr(7));
		std::string        first;
		in >> first;
		if (first == "clear") {
			Clear();
			return true;
		}
		// (r886, roadmap category 5: randomness in a game) the staged battle rolls its armies from this game's own RNG and places them
		// here only: never in a session, where every character is the server's (CLAUDE.md's hard rule). Single-player demo only.
		if (net::MyId() != 0) {
			logger::info("battle: !battle refused: not in a co-op session (the server owns every character)");
			return true;
		}
		int perSide = first.empty() ? 25 : std::atoi(first.c_str());
		int animals = 8;
		in >> animals;
		Stage(std::clamp(perSide, 1, 60), std::clamp(animals, 0, 40));
		return true;
	}

	void Update(float a_delta)
	{
		const auto nowT = std::chrono::steady_clock::now();
		std::erase_if(g_pendingDelete, [&](auto& p) {
			if (nowT < p.second) {
				return false;
			}
			if (p.first && !p.first->IsDeleted()) {
				p.first->SetDelete(true);
			}
			return true;
		});
		for (int n = 0; n < 40 && !g_queue.empty(); ++n) {  // drain setup work, ~40 commands a frame
			auto [ref, cmd] = std::move(g_queue.front());
			g_queue.pop_front();
			if (ref && !ref->IsDeleted()) {
				replica::RunOn(ref.get(), cmd);
			}
		}
		if (g_units.empty()) {
			return;
		}
		g_maxDelta = (std::max)(g_maxDelta, a_delta);
		g_sumDelta += a_delta;
		++g_frames;
		const auto now = std::chrono::steady_clock::now();
		if (now < g_nextReport) {
			return;
		}
		g_nextReport = now + std::chrono::seconds(5);
		int alive[3]{}, fighting[3]{}, total[3]{};  // [2] unused now: beasts fight for a side
		for (auto& u : g_units) {
			auto* a = u.ref ? u.ref->As<RE::Actor>() : nullptr;
			if (!a) {
				continue;
			}
			++total[u.side];
			if (!a->IsDead()) {
				++alive[u.side];
				fighting[u.side] += a->IsInCombat();
			}
		}
		const float t = std::chrono::duration<float>(now - g_started).count();
		logger::info("battle: t={:.0f}s | Iron Host {}/{} alive ({} fighting) | Glass Wardens {}/{} alive ({} fighting) | {:.0f} fps avg, worst frame {:.0f} ms",
			t, alive[0], total[0], fighting[0], alive[1], total[1], fighting[1], g_frames / (std::max)(g_sumDelta, 1e-3f), g_maxDelta * 1000.0f);
		g_maxDelta = g_sumDelta = 0.0f;
		g_frames = 0;
		if (!g_announcedEnd && (alive[0] == 0 || alive[1] == 0) && total[0] && total[1]) {
			logger::info("battle: over after {:.0f}s - {} win with {} standing", t, alive[0] ? "Iron Host" : "Glass Wardens", (std::max)(alive[0], alive[1]));
			g_announcedEnd = true;
		}
	}
}
