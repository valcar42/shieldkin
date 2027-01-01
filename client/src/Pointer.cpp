#include "Pointer.h"

#include <functional>

#include "MainThread.h"
#include "Tune.h"

namespace shieldkin::pointer
{
	namespace
	{
		std::optional<std::pair<float, float>> g_aim;  // a test player aiming at a menu element (u, v)

		constexpr std::uint32_t kTrigger = 33;  // OpenVR Axis1 (trigger)

		struct Hit
		{
			RE::IMenu* menu{ nullptr };
			float      x{ 0.0f }, y{ 0.0f };  // movie viewport pixels
			float      u{ 0.0f }, v{ 0.0f };
			float      distance{ 0.0f };      // world units from the controller
			bool       valid{ false };
		};

		Hit           g_hit;
		float         g_lastX = -1.0f, g_lastY = -1.0f;
		bool          g_pressed = false;
		int           g_clickFrames = 0;  // dev click: hold the button this many more frames
		std::uint32_t g_moves = 0, g_clicks = 0;
		std::chrono::steady_clock::time_point g_nextReport;

		// World-space menus (HUD, map, dialogue, ...) are positioned in the world, not on the quad.
		bool OnQuad(std::string_view a_name)
		{
			return a_name != "HUD Menu" && a_name != "Cursor Menu" && a_name != "Fader Menu" && a_name != "Loading Menu" &&
			       a_name != "Mist Menu" && a_name != "WSActivateRollover" && a_name != "WSEnemyMeters" && a_name != "Dialogue Menu" &&
			       a_name != "Map Menu" && a_name != "StatsMenu" && a_name != "LoadWaitSpinner";
		}

		std::string g_menuName;  // of the menu we're pointing at (diagnostics)

		// The registered name of a menu instance (the VR runtime-data name field is not populated).
		std::string NameOf(RE::UI* a_ui, RE::IMenu* a_menu)
		{
			for (auto& [name, entry] : a_ui->menuMap) {
				if (entry.menu.get() == a_menu) {
					return name.c_str();
				}
			}
			return {};
		}

		// Topmost open menu drawn on the UI quad.
		RE::IMenu* QuadMenu()
		{
			auto* ui = RE::UI::GetSingleton();
			if (!ui) {
				return nullptr;
			}
			for (std::size_t i = ui->menuStack.size(); i-- > 0;) {  // top of the stack first
				auto* menu = ui->menuStack[i].get();
				if (!menu || !menu->uiMovie) {
					continue;
				}
				const auto name = NameOf(ui, menu);
				if (!name.empty() && OnQuad(name)) {
					g_menuName = name;
					return menu;
				}
			}
			return nullptr;
		}

		Hit Cast()
		{
			Hit   hit;
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* vr = player ? player->GetVRNodeData() : nullptr;
			auto* quad = vr ? vr->InWorldUIQuadGeo.get() : nullptr;
			hit.menu = QuadMenu();
			if (!quad || !hit.menu || quad->GetAppCulled()) {
				return hit;
			}
			const float scale = quad->world.scale;
			const float rLocal = quad->worldBound.radius / scale;
			const float halfH = std::sqrt((std::max)(0.01f, rLocal * rLocal - 1.0f));  // x spans [-1,1]; bound gives z
			float fu = tune::Get("pointer.forceU", -1.0f), fv = tune::Get("pointer.forceV", -1.0f);
			if (g_aim) {  // a test player aiming at an element (ClickText)
				fu = g_aim->first, fv = g_aim->second;
			}
			if (fu >= 0.0f && fv >= 0.0f) {
				hit.u = fu;
				hit.v = fv;
			} else {
				const bool  left = tune::Get("pointer.leftHand", 0.0f) != 0.0f;
				auto*       wand = left ? vr->LeftWandNode.get() : vr->RightWandNode.get();
				if (!wand) {
					return hit;
				}
				const auto inv = quad->world.rotate.Transpose();
				const auto o = inv * ((wand->world.translate - quad->world.translate) * (1.0f / scale));
				const auto d = inv * (wand->world.rotate * RE::NiPoint3{ 0.0f, 1.0f, 0.0f });  // wand points along +Y
				if (std::fabs(d.y) < 1e-4f) {
					return hit;
				}
				const float t = -o.y / d.y;  // quad plane: local y = 0
				if (t <= 0.0f) {
					return hit;
				}
				const RE::NiPoint3 p = o + d * t;
				hit.u = (p.x + 1.0f) * 0.5f;
				hit.v = (halfH - p.z) / (2.0f * halfH);
				hit.distance = t * scale;
			}
			if (hit.u < 0.0f || hit.u > 1.0f || hit.v < 0.0f || hit.v > 1.0f) {
				return hit;
			}
			RE::GViewport vp;
			hit.menu->uiMovie->GetViewport(&vp);
			hit.x = vp.left + hit.u * vp.width;
			hit.y = vp.top + hit.v * vp.height;
			hit.valid = true;
			return hit;
		}

		// Menus pause the game, so nothing on the gameplay frame runs while they're open. Each menu's
		// AdvanceMovie runs every frame regardless; patch it per menu class (vtable) on first open.
		using AdvanceFn = void (*)(RE::IMenu*, float, std::uint32_t);
		std::mutex                             g_vtLock;
		std::map<std::uintptr_t, AdvanceFn>    g_originals;  // vtable -> original AdvanceMovie

		void AdvanceThunk(RE::IMenu* a_this, float a_interval, std::uint32_t a_time)
		{
			const auto vt = *reinterpret_cast<std::uintptr_t*>(a_this);
			AdvanceFn  orig = nullptr;
			{
				std::scoped_lock l(g_vtLock);
				if (auto it = g_originals.find(vt); it != g_originals.end()) {
					orig = it->second;
				}
			}
			if (orig) {
				orig(a_this, a_interval, a_time);
			}
			if (a_this == QuadMenu()) {
				Update();  // once per frame, for the topmost quad menu only
			}
		}

		// The game's own laser (UIPointerNode) follows the wand; show it while we point at a menu.
		void ShowLaser(bool a_show)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* vr = player ? player->GetVRNodeData() : nullptr;
			if (auto* node = vr ? vr->UIPointerNode.get() : nullptr) {
				node->SetAppCulled(!a_show);
			}
		}
	}

	void OnMenuOpened(std::string_view a_name)
	{
		auto* ui = RE::UI::GetSingleton();
		auto  menu = ui ? ui->GetMenu(a_name) : RE::GPtr<RE::IMenu>{};
		if (!menu || !OnQuad(a_name)) {
			return;
		}
		const auto vt = *reinterpret_cast<std::uintptr_t*>(menu.get());
		std::scoped_lock l(g_vtLock);
		if (g_originals.contains(vt)) {
			return;
		}
		REL::Relocation<std::uintptr_t> vtbl{ vt };
		g_originals[vt] = reinterpret_cast<AdvanceFn>(vtbl.write_vfunc(0x05, &AdvanceThunk));  // IMenu::AdvanceMovie
		logger::info("pointer: hooked AdvanceMovie for '{}' (vtable {:X})", a_name, vt - REL::Module::get().base());
	}

	void Update()
	{
		if (tune::Get("pointer.enabled", 1.0f) == 0.0f) {
			return;
		}
		g_hit = Cast();
		ShowLaser(g_hit.valid);
		if (g_hit.valid) {
			auto* movie = g_hit.menu->uiMovie.get();
			if (movie->GetMouseCursorCount() == 0) {
				movie->SetMouseCursorCount(1);  // VR creates its menus with mouse input off
				logger::info("pointer: enabled the mouse on '{}'", g_menuName);
			}
			// Scaleform turns the per-frame mouse state into its own hover/press/release events.
			const bool down = g_pressed || g_clickFrames > 0;
			movie->NotifyMouseState(g_hit.x, g_hit.y, down ? 1u : 0u, 0);
			if (g_clickFrames > 0) {
				--g_clickFrames;
			}
			if (std::fabs(g_hit.x - g_lastX) > 0.5f || std::fabs(g_hit.y - g_lastY) > 0.5f) {
				g_lastX = g_hit.x;
				g_lastY = g_hit.y;
				++g_moves;
			}
		}
		if (const auto now = std::chrono::steady_clock::now(); now >= g_nextReport && (g_moves || g_clicks)) {
			g_nextReport = now + std::chrono::seconds(static_cast<int>(tune::Get("pointer.reportSeconds", 5.0f)));
			double fx = -1, fy = -1;
			if (g_hit.valid) {
				fx = g_hit.menu->uiMovie->GetVariableDouble("_root._xmouse");
				fy = g_hit.menu->uiMovie->GetVariableDouble("_root._ymouse");
			}
			auto* race = RE::PlayerCharacter::GetSingleton() ? RE::PlayerCharacter::GetSingleton()->GetRace() : nullptr;
			logger::info("pointer: {} moves, {} clicks; last hit u={:.2f} v={:.2f} -> ({:.0f},{:.0f}) on '{}'; Flash mouse ({:.0f},{:.0f}); player race {}",
				g_moves, g_clicks, g_hit.u, g_hit.v, g_hit.x, g_hit.y, g_hit.menu ? g_menuName : "-", fx, fy, race ? race->GetName() : "?");
			g_moves = g_clicks = 0;
		}
	}

	bool OnButton(const RE::ButtonEvent* a_event)
	{
		if (a_event->GetIDCode() != kTrigger || !g_hit.valid) {
			return false;
		}
		// Only the pointing hand's trigger clicks (primary = right, secondary = left, per VR runtime).
		using D = RE::INPUT_DEVICE;
		const auto dev = a_event->GetDevice();
		const bool primary = dev == D::kVivePrimary || dev == D::kOculusPrimary || dev == D::kWMRPrimary;
		const bool secondary = dev == D::kViveSecondary || dev == D::kOculusSecondary || dev == D::kWMRSecondary;
		const bool left = tune::Get("pointer.leftHand", 0.0f) != 0.0f;
		if (!(left ? secondary : primary)) {
			return false;
		}
		if (a_event->IsDown() && !g_pressed) {
			g_pressed = true;  // reported to Scaleform with the next mouse state
			++g_clicks;
			return true;
		}
		if (a_event->IsUp() && g_pressed) {
			g_pressed = false;
			return true;
		}
		return false;
	}

	bool ClickText(std::string_view a_text)
	{
		auto* menu = QuadMenu();
		RE::GFxValue root;
		if (!menu || !menu->uiMovie->GetVariable(&root, "_root")) {
			return false;
		}
		// The visible clip holding a text field that reads a_text (a menu entry), and its stage bounds.
		std::optional<std::array<double, 4>>                         found;
		std::function<void(const RE::GFxValue&, int)> walk = [&](const RE::GFxValue& a_obj, int a_level) {
			if (found || a_level > 8) {
				return;
			}
			a_obj.VisitMembers([&](const char* a_name, const RE::GFxValue& a_val) {
				if (found || !a_val.IsDisplayObject() || std::string_view(a_name) == "_parent") {
					return;
				}
				RE::GFxValue vis, text;
				a_val.GetMember("_visible", &vis);
				if (vis.IsBool() && !vis.GetBool()) {
					return;
				}
				a_val.GetMember("text", &text);
				if (text.IsString() && std::string_view(text.GetString()) == a_text) {
					RE::GFxValue b, arg = root, xmin, ymin, xmax, ymax;
					if (const_cast<RE::GFxValue&>(a_obj).Invoke("getBounds", &b, &arg, 1) && b.IsObject()) {
						b.GetMember("xMin", &xmin), b.GetMember("yMin", &ymin), b.GetMember("xMax", &xmax), b.GetMember("yMax", &ymax);
						if (xmin.IsNumber() && xmax.GetNumber() > xmin.GetNumber()) {
							found = std::array<double, 4>{ xmin.GetNumber(), ymin.GetNumber(), xmax.GetNumber(), ymax.GetNumber() };
						}
					}
					return;
				}
				walk(a_val, a_level + 1);
			});
		};
		walk(root, 0);
		if (!found) {
			return false;
		}
		// Aim where a person would point (the entry's centre) and press: the same path as the laser.
		const auto r = menu->uiMovie->GetVisibleFrameRect();
		const double cx = ((*found)[0] + (*found)[2]) / 2, cy = ((*found)[1] + (*found)[3]) / 2;
		g_aim = { static_cast<float>((cx - r.left) / (r.right - r.left)), static_cast<float>((cy - r.top) / (r.bottom - r.top)) };
		logger::info("pointer: aiming at '{}' in '{}' (u={:.2f} v={:.2f})", a_text, g_menuName, g_aim->first, g_aim->second);
		std::thread([] {
			std::this_thread::sleep_for(std::chrono::milliseconds(400));  // the pointer moves there first
			SKSE::GetTaskInterface()->AddUITask([] { mainthread::Probe("pointer.Click (UI task)"); Click(); });
			std::this_thread::sleep_for(std::chrono::milliseconds(600));
			g_aim.reset();
		}).detach();
		return true;
	}

	void DumpSwf(int a_depth)
	{
		auto* menu = QuadMenu();
		if (!menu) {
			logger::warn("swf: no quad menu open");
			return;
		}
		RE::GFxValue root;
		if (!menu->uiMovie->GetVariable(&root, "_root")) {
			return;
		}
		logger::info("swf: display list of '{}' (stage bounds via getBounds(_root))", g_menuName);
		std::function<void(const RE::GFxValue&, const std::string&, int)> walk = [&](const RE::GFxValue& a_obj, const std::string& a_path, int a_level) {
			if (a_level > a_depth) {
				return;
			}
			a_obj.VisitMembers([&](const char* a_name, const RE::GFxValue& a_val) {
				if (!a_val.IsDisplayObject() || std::string_view(a_name) == "_parent") {
					return;
				}
				RE::GFxValue b;
				RE::GFxValue arg = root;
				RE::GFxValue xmin, ymin, xmax, ymax, vis, text;
				// getBounds can fail (non-clip display objects): never touch a result that isn't an object.
				if (const_cast<RE::GFxValue&>(a_val).Invoke("getBounds", &b, &arg, 1) && b.IsObject()) {
					b.GetMember("xMin", &xmin);
					b.GetMember("yMin", &ymin);
					b.GetMember("xMax", &xmax);
					b.GetMember("yMax", &ymax);
				}
				a_val.GetMember("_visible", &vis);
				a_val.GetMember("text", &text);
				const std::string path = a_path + "." + a_name;
				logger::info("swf: {}{} [{:.0f},{:.0f} - {:.0f},{:.0f}] vis={} {}", std::string(a_level * 2, ' '), path,
					xmin.IsNumber() ? xmin.GetNumber() : -1, ymin.IsNumber() ? ymin.GetNumber() : -1, xmax.IsNumber() ? xmax.GetNumber() : -1,
					ymax.IsNumber() ? ymax.GetNumber() : -1, vis.IsBool() ? vis.GetBool() : false, text.IsString() ? std::string("\"") + text.GetString() + "\"" : "");
				walk(a_val, path, a_level + 1);
			});
		};
		walk(root, "_root", 0);
	}

	void Click()
	{
		g_hit = Cast();
		if (!g_hit.valid) {
			logger::warn("pointer: click - not pointing at a menu");
			return;
		}
		g_clickFrames = 4;  // press for a few frames, then release (via Update's mouse state)
		++g_clicks;
		// Flash's own idea of where the mouse is (stage coordinates) validates the quad->movie mapping.
		const double fx = g_hit.menu->uiMovie->GetVariableDouble("_root._xmouse");
		const double fy = g_hit.menu->uiMovie->GetVariableDouble("_root._ymouse");
		const auto   r = g_hit.menu->uiMovie->GetVisibleFrameRect();
		logger::info("pointer: clicked '{}' u={:.2f} v={:.2f} -> viewport ({:.0f},{:.0f}); Flash mouse ({:.0f},{:.0f}), expected ({:.0f},{:.0f})",
			g_menuName, g_hit.u, g_hit.v, g_hit.x, g_hit.y, fx, fy, r.left + g_hit.u * (r.right - r.left), r.top + g_hit.v * (r.bottom - r.top));
	}
}
