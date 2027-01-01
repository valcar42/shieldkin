#include "MenuHands.h"

#include "Gates.h"

#include <atomic>
#include <format>
#include <vector>

// The game's rules (SkyrimVR.exe 1.4.15, Ghidra; docs/re/VRHANDS.md). While the game is in menu mode, PlayerCharacter's VR update
// +0x6ACF50 runs each frame (play has its own path, untouched here) and calls
//   +0x6ABD50  the hands' IK: each 1st-person arm reaches its wand, or is sent out of sight. Reach while the hand "shows"; one
//              override: bAlwaysShowHands:VR && bShowHandsWhileSheathed:VRInput reaches regardless (a menu included).
//   +0x6ADF80  visibility: the controller models (VR nodes +0x4A0 / +0x508, built from the OpenVR render model, else
//              sWandModelName:VRWand = vive_motionController.nif) and the hand nodes (NPCLHnd / NPCRHnd) culled or shown.
//              Controllers instead of hands while the UI quad's node (uiNode, +0x428) is drawn, or MapMenu / StatsMenu is open.
// The floating hands are the 1st-person 3D (Get3D1(true)) and its biped's parts (the hands' skin, worn gloves), all culled in menu mode.
// With the gate on, in exactly that menu case: around the IK, the override's two settings are 1 (put back right after), so the hands
// reach the wands as in play; after the visibility pass the controller models are culled and the hand nodes, the 1st-person 3D and its
// biped's parts (not weapons or torches) shown. The laser (UIPointerNode) is left alone: if it hangs under a controller model, only
// that model's other children are culled. Seen in game 2026-11-07 (chest-take, --capture): Index controllers before, the hands after.
namespace shieldkin::menuhands
{
	std::string Summary();

	namespace
	{
		using IkFn = void (*)(RE::PlayerCharacter*, float);
		using VisFn = void (*)(RE::PlayerCharacter*);

		constexpr std::uintptr_t kIkCall = 0x6ACFC0;   // CALL +0x6ABD50 in +0x6ACF50
		constexpr std::uintptr_t kIkFn = 0x6ABD50;
		constexpr std::uintptr_t kVisCall = 0x6AD032;  // CALL +0x6ADF80 in +0x6ACF50
		constexpr std::uintptr_t kVisFn = 0x6ADF80;

		SKSE::Trampoline g_tramp{ "shieldkin-menuhands" };
		IkFn             g_ik = nullptr;
		VisFn            g_vis = nullptr;
		RE::Setting*     g_always = nullptr;    // bAlwaysShowHands:VR
		RE::Setting*     g_sheathed = nullptr;  // bShowHandsWhileSheathed:VRInput
		RE::Setting*     g_motion = nullptr;    // bUsingMotionControllers:VRInput
		RE::Setting*     g_debugWands = nullptr;  // bDebugAlwaysShowWands:VR (the game's own: wands always; we leave them then)
		bool             g_installed = false;
		bool             g_was = false;  // last frame was the menu case
		std::vector<RE::NiPointer<RE::NiAVObject>> g_culled;  // controller-model children we culled (the game never resets them)
		std::atomic<std::uint64_t> g_frames{ 0 }, g_menuFrames{ 0 }, g_ikMenu{ 0 };

		RE::Setting* Find(const char* a_name)
		{
			if (auto* prefs = RE::INIPrefSettingCollection::GetSingleton()) {
				if (auto* s = prefs->GetSetting(a_name)) {
					return s;
				}
			}
			if (auto* ini = RE::INISettingCollection::GetSingleton()) {
				return ini->GetSetting(a_name);
			}
			return nullptr;
		}

		bool Drawn(RE::NiAVObject* a_obj) { return a_obj && !a_obj->GetAppCulled(); }

		// The game's condition for controllers instead of hands that comes from a menu (+0x6ADF80, the uiNode / MapMenu /
		// StatsMenu terms); its other terms (the hands not ready, an actor-state bit) are left to the game.
		bool MenuCase(RE::PlayerCharacter* a_player, const char** a_why = nullptr)
		{
			if (!g_motion || !g_motion->data.b || (g_debugWands && g_debugWands->data.b)) {
				return false;
			}
			auto* vr = a_player ? a_player->GetVRNodeData() : nullptr;
			if (!vr) {
				return false;
			}
			const char* why = nullptr;
			if (Drawn(vr->uiNode.get())) {
				why = "the UI quad";
			} else if (auto* ui = RE::UI::GetSingleton()) {
				if (ui->IsMenuOpen(RE::MapMenu::MENU_NAME)) {
					why = "MapMenu";
				} else if (ui->IsMenuOpen(RE::StatsMenu::MENU_NAME)) {
					why = "StatsMenu";
				}
			}
			if (a_why) {
				*a_why = why;
			}
			return why != nullptr;
		}

		bool Under(RE::NiAVObject* a_obj, RE::NiAVObject* a_root)
		{
			for (auto* o = a_obj; o; o = o->parent) {
				if (o == a_root) {
					return true;
				}
			}
			return false;
		}

		void HideModel(RE::NiAVObject* a_model, RE::NiAVObject* a_pointer)
		{
			if (!a_model) {
				return;
			}
			auto* node = a_model->AsNode();
			if (!node || !a_pointer || !Under(a_pointer, a_model)) {
				a_model->SetAppCulled(true);  // (the game sets the model's own flag every frame: nothing to put back)
				return;
			}
			for (auto& child : node->GetChildren()) {
				if (child && !Under(a_pointer, child.get()) && !child->GetAppCulled()) {
					child->SetAppCulled(true);
					g_culled.emplace_back(child);
				}
			}
		}

		void Restore()
		{
			for (auto& c : g_culled) {
				if (c) {
					c->SetAppCulled(false);
				}
			}
			g_culled.clear();
		}

		void IkThunk(RE::PlayerCharacter* a_player, float a_delta)
		{
			if (!MenuCase(a_player) || !g_always || !g_sheathed) {
				g_ik(a_player, a_delta);
				return;
			}
			const bool always = g_always->data.b, sheathed = g_sheathed->data.b;
			g_always->data.b = true;
			g_sheathed->data.b = true;
			g_ik(a_player, a_delta);
			g_always->data.b = always;
			g_sheathed->data.b = sheathed;
			g_ikMenu++;
		}

		int g_diag = 0;  // diagnostic lines left this session

		std::string Pos(RE::NiAVObject* a_obj)
		{
			if (!a_obj) {
				return "none";
			}
			const auto& t = a_obj->world.translate;
			return std::format("({:.0f},{:.0f},{:.0f}){}", t.x, t.y, t.z, a_obj->GetAppCulled() ? " culled" : "");
		}

		void Diag(RE::PlayerCharacter* a_player, const char* a_when)
		{
			if (g_diag <= 0) {
				return;
			}
			--g_diag;
			auto* vr = a_player->GetVRNodeData();
			auto* hands = a_player->Get3D1(true);
			logger::info("menuhands: {}: hands' 3D '{}' {} | R wand {} model {} hand {} | L wand {} model {} hand {} | {}", a_when,
				hands ? hands->name.c_str() : "", Pos(hands), Pos(vr->RightWandNode.get()), Pos(vr->RightValveIndexControllerNode.get()), Pos(vr->NPCRHnd.get()),
				Pos(vr->LeftWandNode.get()), Pos(vr->LeftValveIndexControllerNode.get()), Pos(vr->NPCLHnd.get()), Summary());
			// (where each 3D hangs, and what under the hands' 3D is drawn: the hands are not drawn in menu mode even with it un-culled)
			for (bool first : { true, false }) {
				std::string up;
				int         n = 0;
				for (auto* o = a_player->Get3D1(first); o && n < 10; o = o->parent, ++n) {
					up += std::format(" < '{}'{}", o->name.c_str(), o->GetAppCulled() ? " CULLED" : "");
				}
				logger::info("menuhands: {}: Get3D1({}) parents{}", a_when, first, up);
			}
			if (auto* node = hands ? hands->AsNode() : nullptr) {
				std::string kids;
				for (auto& c : node->GetChildren()) {
					if (c) {
						kids += std::format(" '{}' {}{} flags {:X};", c->name.c_str(), c->GetRTTI() ? c->GetRTTI()->name : "?", c->GetAppCulled() ? " CULLED" : "",
							c->GetFlags().underlying());
					}
				}
				logger::info("menuhands: {}: hands' 3D children:{}", a_when, kids);
			}
			if (auto* biped = *reinterpret_cast<RE::BipedAnim**>(reinterpret_cast<std::uintptr_t>(a_player) + 0xFE8)) {
				std::string parts;
				for (auto& part : biped->objects) {
					if (auto* clone = part.partClone.get()) {
						parts += std::format(" '{}'{}{};", clone->name.c_str(), Under(clone, hands) ? "" : " (not under the hands' 3D)", clone->GetAppCulled() ? " CULLED" : "");
					}
				}
				logger::info("menuhands: {}: biped +0xFE8 parts:{}", a_when, parts);
			}
		}

		// Menu mode also hides what the 1st-person biped wears (+0x6ACF50 calls +0x1DB560 on the biped at player +0xFE8 with "hidden" while a
		// pausing menu is open, UI +0x17C, or a book): every part's 3D culled, the hands' skin (HandMaleVR) and gloves included. The game
		// acts only when that flag changes, and shows them all again when the menu closes. Shown here again, but for weapons and torches
		// (the game's own two exceptions there): the hands stay empty in a menu.
		void ShowBipedParts(RE::PlayerCharacter* a_player)
		{
			auto* biped = *reinterpret_cast<RE::BipedAnim**>(reinterpret_cast<std::uintptr_t>(a_player) + 0xFE8);
			if (!biped) {
				return;
			}
			for (auto& part : biped->objects) {
				auto* clone = part.partClone.get();
				if (!clone || (part.item && (part.item->Is(RE::FormType::Weapon) || part.item->Is(RE::FormType::Light)))) {
					continue;
				}
				clone->SetAppCulled(false);
			}
		}

		void VisThunk(RE::PlayerCharacter* a_player)
		{
			g_vis(a_player);
			g_frames++;
			const char* why = nullptr;
			const bool  menu = MenuCase(a_player, &why);
			auto*       vr = a_player ? a_player->GetVRNodeData() : nullptr;
			if (!menu || !vr) {
				if (g_was) {
					Restore();
					g_was = false;
					logger::info("menuhands: menu case over: the game's hands and controllers again ({})", Summary());
					Diag(a_player, "after");
				}
				return;
			}
			g_menuFrames++;
			auto* pointer = vr->UIPointerNode.get();
			if (!g_was) {
				auto* l = vr->LeftValveIndexControllerNode.get();
				auto* r = vr->RightValveIndexControllerNode.get();
				logger::info("menuhands: {}: hands kept, controller models hidden (left model {} '{}' laser under it {}; right model {} '{}' laser under it {}; hands L {} R {})",
					why, l ? l->GetRTTI() ? l->GetRTTI()->name : "?" : "none", l ? l->name.c_str() : "", l && pointer && Under(pointer, l),
					r ? r->GetRTTI() ? r->GetRTTI()->name : "?" : "none", r ? r->name.c_str() : "", r && pointer && Under(pointer, r),
					vr->NPCLHnd ? "yes" : "none", vr->NPCRHnd ? "yes" : "none");
				Diag(a_player, "the game's menu frame");
			}
			Restore();  // (re-cull from scratch: a model rebuilt by a controller reconnecting is new)
			HideModel(vr->LeftValveIndexControllerNode.get(), pointer);
			HideModel(vr->RightValveIndexControllerNode.get(), pointer);
			for (auto* hand : { vr->NPCLHnd.get(), vr->NPCRHnd.get() }) {
				if (hand) {
					hand->SetAppCulled(false);
				}
			}
			if (auto* hands = a_player->Get3D1(true)) {
				hands->SetAppCulled(false);
			}
			ShowBipedParts(a_player);
			if (!g_was || g_menuFrames % 300 == 0) {
				Diag(a_player, "ours");
			}
			g_was = true;
		}

		bool CallsTo(std::uintptr_t a_site, std::uintptr_t a_target)
		{
			const auto at = REL::Relocation<std::uintptr_t>{ REL::Offset(a_site) }.address();
			const auto want = REL::Relocation<std::uintptr_t>{ REL::Offset(a_target) }.address();
			if (*reinterpret_cast<std::uint8_t*>(at) != 0xE8) {
				return false;
			}
			const auto rel = *reinterpret_cast<std::int32_t*>(at + 1);
			return at + 5 + rel == want;
		}
	}

	void Install()
	{
		if (!gates::Get().handsInMenus) {
			return;
		}
		if (!REL::Module::IsVR()) {
			logger::info("menuhands: not VR: nothing to do");
			return;
		}
		if (!CallsTo(kIkCall, kIkFn) || !CallsTo(kVisCall, kVisFn)) {
			logger::error("menuhands: the VR hand update is not the call it should be (another exe or a mod's hook there): left to the game");
			return;
		}
		g_always = Find("bAlwaysShowHands:VR");
		g_sheathed = Find("bShowHandsWhileSheathed:VRInput");
		g_motion = Find("bUsingMotionControllers:VRInput");
		g_debugWands = Find("bDebugAlwaysShowWands:VR");
		if (!g_always || !g_sheathed || !g_motion) {
			logger::error("menuhands: the game's hand settings are missing (always {} sheathed {} motion {}): left to the game", g_always != nullptr,
				g_sheathed != nullptr, g_motion != nullptr);
			return;
		}
		g_tramp.create(32);
		const auto at = [](std::uintptr_t a_off) { return REL::Relocation<std::uintptr_t>{ REL::Offset(a_off) }.address(); };
		g_ik = reinterpret_cast<IkFn>(g_tramp.write_call<5>(at(kIkCall), &IkThunk));
		g_vis = reinterpret_cast<VisFn>(g_tramp.write_call<5>(at(kVisCall), &VisThunk));
		g_installed = true;
		g_diag = 6;  // (the first menu frame, the game's and ours, and a few later: where the hands and controllers are)
		logger::info("menuhands: hooked: hands instead of controller models in menus (bAlwaysShowHands {} bShowHandsWhileSheathed {} motion {})",
			g_always->data.b, g_sheathed->data.b, g_motion->data.b);
	}

	std::string Summary()
	{
		return std::format("menuhands: installed {} frames {} menu frames {} menu IK {} in menu {}", g_installed, g_frames.load(), g_menuFrames.load(),
			g_ikMenu.load(), g_was);
	}
}
