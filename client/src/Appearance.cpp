#include "Appearance.h"

#include "Net.h"
#include "NewRun.h"
#include "Quests.h"

#include <map>
#include <mutex>
#include <set>

namespace shieldkin::appearance
{
	namespace
	{
		constexpr RE::FormID kStandInBase = 0x00106A61;  // the avatar stand-in (Avatars.cpp)

		std::mutex                                   g_lock;
		std::map<std::uint16_t, sk::net::Appearance> g_received;  // from the net thread
		std::map<std::uint16_t, RE::TESNPC*>         g_bases;     // made on the game thread
		std::set<std::uint16_t>                      g_changed;

		std::uint32_t Packed(const RE::Color& c) { return (std::uint32_t(c.red) << 24) | (std::uint32_t(c.green) << 16) | (std::uint32_t(c.blue) << 8) | c.alpha; }

		bool SameLook(const sk::net::Appearance& a, const sk::net::Appearance& b)
		{
			return a.race == b.race && a.female == b.female && a.weight == b.weight && a.height == b.height && a.hairColor == b.hairColor &&
			       a.faceDetails == b.faceDetails && a.skinColor == b.skinColor && a.headParts == b.headParts && a.morphs == b.morphs &&
			       a.presets == b.presets;
		}
	}

	sk::net::Appearance Capture()
	{
		sk::net::Appearance a;
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* base = player ? player->GetActorBase() : nullptr;
		if (!base) {
			return a;
		}
		const auto id = [](const RE::TESForm* f) { return f ? quests::ToServer(f->GetFormID()) : 0; };
		a.race = id(player->GetRace());
		a.female = base->IsFemale();
		a.weight = base->weight;
		a.height = base->height;
		if (base->headRelatedData) {
			a.hairColor = id(base->headRelatedData->hairColor);
			a.faceDetails = id(base->headRelatedData->faceDetails);
		}
		for (std::int8_t k = 0; base->headParts && k < base->numHeadParts; ++k) {
			if (base->headParts[k]) {
				a.headParts.push_back(id(base->headParts[k]));
			}
		}
		if (base->faceData) {
			a.morphs.assign(std::begin(base->faceData->morphs), std::end(base->faceData->morphs));
			a.presets.assign(std::begin(base->faceData->parts), std::end(base->faceData->parts));
		}
		a.skinColor = Packed(base->bodyTintColor);
		for (auto* mask : player->GetPlayerRuntimeData().tintMasks) {  // the player's skin tone lives in its tint masks
			if (mask && mask->type.all(RE::TintMask::Type::kSkinTone)) {
				a.skinColor = Packed(mask->color);
			}
		}
		return a;
	}

	void SendMine()
	{
		if (net::MyId() == 0) {
			return;
		}
		auto a = Capture();
		if (a.race) {
			net::SendReliable(sk::net::Encode(a));
			logger::info("appearance: sent ours ({} head parts, {} morphs)", a.headParts.size(), a.morphs.size());
		}
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h)
	{
		std::scoped_lock l(g_lock);
		const auto n = g_received.size();
		g_received.clear(), g_bases.clear(), g_changed.clear();  // (a number is another player's in the new run; each look is told again at the join)
		return n;
	}

	void OnAppearance(sk::net::Appearance a_appearance)
	{
		std::scoped_lock l(g_lock);
		const auto id = a_appearance.player;
		// Every game sends its look again after each load screen: the same look again is no change. Remaking
		// the body for it deleted one whose 3D was still loading, and the engine's head loader crashed on it
		// (m6ak: the host's game, 15:10:09, QueuedHead for Freya's body placed 64 ms before).
		if (auto it = g_received.find(id); it != g_received.end() && SameLook(it->second, a_appearance)) {
			return;
		}
		g_received[id] = std::move(a_appearance);
		g_bases.erase(id);  // remade on the game thread
		g_changed.insert(id);
	}

	RE::TESNPC* MakeBase(const sk::net::Appearance& a, std::string_view a_name)
	{
		auto* standIn = RE::TESForm::LookupByID<RE::TESNPC>(kStandInBase);
		auto* copy = standIn ? standIn->CreateDuplicateForm(false, nullptr) : nullptr;
		auto* npc = copy ? copy->As<RE::TESNPC>() : nullptr;
		if (!npc) {
			return nullptr;
		}
		const auto local = [](std::uint32_t f) { return f ? RE::TESForm::LookupByID(quests::ToLocal(f)) : nullptr; };
		if (auto* race = local(a.race) ? local(a.race)->As<RE::TESRace>() : nullptr) {
			npc->race = race;
		}
		if (a.female) {
			npc->actorData.actorBaseFlags.set(RE::ACTOR_BASE_DATA::Flag::kFemale);
		} else {
			npc->actorData.actorBaseFlags.reset(RE::ACTOR_BASE_DATA::Flag::kFemale);
		}
		npc->weight = a.weight;
		npc->height = a.height > 0.0f ? a.height : 1.0f;
		if (!npc->headRelatedData) {
			npc->headRelatedData = new RE::TESNPC::HeadRelatedData();
		}
		npc->headRelatedData->hairColor = local(a.hairColor) ? local(a.hairColor)->As<RE::BGSColorForm>() : nullptr;
		npc->headRelatedData->faceDetails = local(a.faceDetails) ? local(a.faceDetails)->As<RE::BGSTextureSet>() : nullptr;
		std::vector<RE::BGSHeadPart*> parts;
		for (auto f : a.headParts) {
			if (auto* hp = local(f) ? local(f)->As<RE::BGSHeadPart>() : nullptr) {
				parts.push_back(hp);
			}
		}
		npc->headParts = RE::calloc<RE::BGSHeadPart*>(parts.size(), sizeof(RE::BGSHeadPart*));
		std::copy(parts.begin(), parts.end(), npc->headParts);
		npc->numHeadParts = static_cast<std::int8_t>(parts.size());
		if (!a.morphs.empty() || !a.presets.empty()) {
			auto* face = RE::calloc<RE::TESNPC::FaceData>(1, sizeof(RE::TESNPC::FaceData));
			std::copy_n(a.morphs.begin(), (std::min)(a.morphs.size(), std::size(face->morphs)), face->morphs);
			std::copy_n(a.presets.begin(), (std::min)(a.presets.size(), std::size(face->parts)), face->parts);
			npc->faceData = face;
		}
		npc->bodyTintColor = RE::Color(static_cast<std::uint8_t>(a.skinColor >> 24), static_cast<std::uint8_t>(a.skinColor >> 16),
			static_cast<std::uint8_t>(a.skinColor >> 8), static_cast<std::uint8_t>(a.skinColor));
		npc->voiceType = nullptr;  // players speak through voice chat
		npc->SetFullName(std::string(a_name).c_str());
		return npc;
	}

	RE::TESNPC* BaseFor(std::uint16_t a_player)
	{
		std::scoped_lock l(g_lock);
		if (auto it = g_bases.find(a_player); it != g_bases.end()) {
			return it->second;
		}
		auto rx = g_received.find(a_player);
		if (rx == g_received.end()) {
			return nullptr;
		}
		const auto name = net::NameOf(a_player);
		auto*      npc = MakeBase(rx->second, name.empty() ? std::format("Player #{}", a_player) : name);
		g_bases[a_player] = npc;
		logger::info("appearance: made player #{}'s base {:08X}", a_player, npc ? npc->GetFormID() : 0);
		return npc;
	}

	void OnPreLoad()
	{
		// (round 61, docs/re/crash-load-over-save.md: the bases we duplicated are runtime forms of the game the load tears down; a pointer
		// kept past it is to a form the load may free, or an id it gives some other form. Each is made again, after the load, when a body
		// is next placed. A base the engine does not free stays behind unused: a few KB a load)
		std::scoped_lock l(g_lock);
		if (!g_bases.empty()) {
			std::string ids;
			for (const auto& [id, npc] : g_bases) {
				ids += std::format(" #{}={:08X}", id, npc ? npc->GetFormID() : 0u);
			}
			logger::info("appearance: a save loads: {} players' bases let go ({}), made again after it", g_bases.size(), ids.substr(1));
		}
		g_bases.clear();
	}

	bool TakeChanged(std::uint16_t a_player)
	{
		std::scoped_lock l(g_lock);
		return g_changed.erase(a_player) > 0;
	}
}
