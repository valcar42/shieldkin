#include "Menus.h"

#include "Gates.h"
#include "MainThread.h"
#include "MenuPauseRules.h"
#include "Net.h"
#include "Vote.h"

#include <array>
#include <atomic>
#include <chrono>
#include <utility>

namespace shieldkin::menus
{
	namespace
	{
		namespace mp = shieldkin::menupause;

		// ---- AdvanceMovie (IMenu vfunc 05, the same slot in VR): the menu pass ----
		// Patched per menu class the first time one of the listed menus is created (its own vtable: each class has one), so the thunk finds
		// the original by the object's vtable. Written and read on the main thread (the UI creates and advances menus there); the array is
		// append-only and published with a release store, so a reader elsewhere sees a complete entry or none.
		using Advance_t = void (*)(RE::IMenu*, float, std::uint32_t);
		struct Patched
		{
			std::uintptr_t vtbl{};
			Advance_t      orig{};
		};
		std::array<Patched, 64> g_patched{};
		std::atomic<std::size_t> g_nPatched{ 0 };

		Advance_t Original(const RE::IMenu* a_menu)
		{
			const auto vt = *reinterpret_cast<const std::uintptr_t*>(a_menu);
			const auto n = g_nPatched.load(std::memory_order_acquire);
			for (std::size_t i = 0; i < n; ++i) {
				if (g_patched[i].vtbl == vt) {
					return g_patched[i].orig;
				}
			}
			return nullptr;
		}

		void AdvanceThunk(RE::IMenu* a_this, float a_interval, std::uint32_t a_time)
		{
			if (const auto orig = Original(a_this)) {
				orig(a_this, a_interval, a_time);
			}
			mainthread::MenuPass();  // (after the menu's own advance: its movie is between frames; a no-op off the main thread or while frames run)
		}

		void PatchAdvance(RE::IMenu* a_menu, std::string_view a_name)
		{
			const auto vt = *reinterpret_cast<std::uintptr_t*>(a_menu);
			if (!vt || Original(a_menu)) {
				return;
			}
			const auto n = g_nPatched.load(std::memory_order_relaxed);
			if (n >= g_patched.size()) {
				return;
			}
			const auto slot = vt + sizeof(void*) * 5;
			g_patched[n] = Patched{ vt, *reinterpret_cast<Advance_t*>(slot) };
			g_nPatched.store(n + 1, std::memory_order_release);  // (before the write: the thunk must find its original from the first call)
			REL::safe_write(slot, reinterpret_cast<std::uintptr_t>(&AdvanceThunk));
			logger::info("menus: {}'s AdvanceMovie runs the menu pass (vtable {:X})", a_name, vt - REL::Module::get().base());
		}

		// ---- create: the pause decision ----
		std::array<RE::UI::Create_t*, mp::kMenus.size()> g_create{};
		std::array<std::uint32_t, mp::kMenus.size()>     g_unpaused{};  // how many times each opened unpaused (logs)

		// The engine's own pause flags of each menu, recorded the first time we see an instance (before we change anything).
		using F = RE::UI_MENU_FLAGS;
		constexpr std::uint32_t kPauseBits = static_cast<std::uint32_t>(F::kPausesGame) | static_cast<std::uint32_t>(F::kFreezeFramePause) |
		                                     static_cast<std::uint32_t>(F::kFreezeFrameBackground);
		std::array<std::uint32_t, mp::kMenus.size()> g_origBits{};
		std::array<bool, mp::kMenus.size()>          g_seen{};
		std::array<int, mp::kMenus.size()>           g_state{};  // 0 unknown, 1 pauses, 2 unpaused (logs a change)

		mp::Context Now()
		{
			auto* ui = RE::UI::GetSingleton();
			return mp::Context{ gates::Get().unpausedMenus, net::Enabled(), ui && ui->IsMenuOpen(RE::MainMenu::MENU_NAME), vote::WantsPause() };
		}

		// Set one CLOSED menu's pause flags for the context now (the UI counts numPausesGame from the flags at the show and uncounts them at
		// the hide, so they are never changed while the menu is up). VR keeps some menus alive for the whole session (batch-1117-1655: the
		// Inventory, Magic, Journal, Map menus and the message box are created once, at the first load), so this runs on every frame for the
		// live instances too, not only at a create: a box made before we joined, or before a vote, follows the rule at its next show.
		void Apply(std::size_t a_i, RE::IMenu* a_menu, const mp::Context& a_c, const char* a_how)
		{
			const auto& e = mp::kMenus[a_i];
			const auto  bits = static_cast<std::uint32_t>(a_menu->menuFlags.underlying());
			if (!g_seen[a_i]) {
				g_seen[a_i] = true;
				g_origBits[a_i] = bits & kPauseBits;
			}
			if (!(g_origBits[a_i] & static_cast<std::uint32_t>(F::kPausesGame))) {
				return;  // (the engine never pauses for it)
			}
			const bool unpause = mp::Unpause(e.name, a_c);
			const auto want = unpause ? (bits & ~kPauseBits) : ((bits & ~kPauseBits) | g_origBits[a_i]);
			if (want != bits) {
				a_menu->menuFlags = static_cast<F>(want);
			}
			const int st = unpause ? 2 : 1;
			if (st != g_state[a_i]) {
				const bool first = g_state[a_i] == 0;
				g_state[a_i] = st;
				if (unpause) {
					if (const auto k = ++g_unpaused[a_i]; k <= 10 || k % 100 == 0) {
						logger::info("menus: {} does not pause the game ({}; [Experimental] UnpausedMenus)", e.name, a_how);
					}
				} else if (a_c.gate && a_c.multiplayer) {
					logger::info("menus: {} pauses the game ({}): {}", e.name, a_how, a_c.votePause && e.rule == mp::Rule::kUnlessVote ? "the party vote" : std::string(e.why));
				} else if (!first) {
					logger::info("menus: {} pauses the game again ({}: {})", e.name, a_how, !a_c.multiplayer ? "not in a multiplayer game" : "the main menu");
				}
			}
		}

		template <std::size_t I>
		RE::IMenu* Create()
		{
			auto* menu = g_create[I] ? g_create[I]() : nullptr;
			if (!menu) {
				return menu;
			}
			PatchAdvance(menu, mp::kMenus[I].name);
			Apply(I, menu, Now(), "created");
			return menu;
		}

		std::array<RE::BSFixedString, mp::kMenus.size()>& Names()
		{
			static std::array<RE::BSFixedString, mp::kMenus.size()> names = [] {
				std::array<RE::BSFixedString, mp::kMenus.size()> n;
				for (std::size_t i = 0; i < n.size(); ++i) {
					n[i] = RE::BSFixedString(mp::kMenus[i].name.data());
				}
				return n;
			}();
			return names;
		}

		std::array<bool, mp::kMenus.size()> g_wasUp{};
		std::array<std::uint32_t, mp::kMenus.size()> g_upLogs{};
	}

	void Refresh()
	{
		auto* ui = RE::UI::GetSingleton();
		if (!ui) {
			return;
		}
		const auto c = Now();
		auto&      names = Names();
		for (std::size_t i = 0; i < names.size(); ++i) {
			const auto it = ui->menuMap.find(names[i]);
			if (it == ui->menuMap.end() || !it->second.menu) {
				continue;
			}
			auto* menu = it->second.menu.get();
			PatchAdvance(menu, mp::kMenus[i].name);
			const bool up = ui->IsMenuOpen(mp::kMenus[i].name);
			if (up && !g_wasUp[i] && !ui->GameIsPaused() && c.gate && c.multiplayer) {
				if (const auto k = ++g_upLogs[i]; k <= 20 || k % 100 == 0) {
					logger::info("menus: {} is up, the game runs ({} times)", mp::kMenus[i].name, k);  // (the gym's proof that it did not pause)
				}
			}
			g_wasUp[i] = up;
			if (!up) {
				Apply(i, menu, c, "live");
			}
		}
	}

	namespace
	{

		template <std::size_t... Is>
		void WrapAll(RE::UI* a_ui, std::index_sequence<Is...>)
		{
			std::size_t n = 0;
			const auto  wrap = [&](std::size_t a_i, RE::UI::Create_t* a_fn) {
                const auto it = a_ui->menuMap.find(RE::BSFixedString(mp::kMenus[a_i].name.data()));
                if (it == a_ui->menuMap.end() || !it->second.create) {
                    logger::info("menus: {} isn't registered: left as it is", mp::kMenus[a_i].name);
                    return;
                }
                g_create[a_i] = it->second.create;
                it->second.create = a_fn;
                ++n;
			};
			(wrap(Is, &Create<Is>), ...);
			logger::info("menus: {} of {} menus wrapped; UnpausedMenus {} (in a multiplayer game: {} unpaused, the rest keep pausing)", n, mp::kMenus.size(),
				gates::Get().unpausedMenus ? "on" : "off", gates::Get().unpausedMenus ? "the table's" : "none");
		}

		std::chrono::steady_clock::time_point g_nextCheck{};
	}

	void Install()
	{
		auto* ui = RE::UI::GetSingleton();
		if (!ui) {
			logger::warn("menus: no UI: menus pause as the engine has them");
			return;
		}
		WrapAll(ui, std::make_index_sequence<mp::kMenus.size()>{});
	}

	void Update()
	{
		Refresh();
		if (!gates::Get().unpausedMenus || !net::Enabled()) {
			return;
		}
		const auto now = std::chrono::steady_clock::now();
		if (now < g_nextCheck) {
			return;
		}
		g_nextCheck = now + std::chrono::milliseconds(250);
		auto* ui = RE::UI::GetSingleton();
		if (!ui || !ui->IsMenuOpen(RE::ContainerMenu::MENU_NAME) || ui->GameIsPaused()) {
			return;  // (a frame runs, so the game is not paused: the container menu, if up, is an unpaused one)
		}
		auto* player = RE::PlayerCharacter::GetSingleton();
		if (!player) {
			return;
		}
		const auto ref = RE::TESObjectREFR::LookupByHandle(RE::ContainerMenu::GetTargetRefHandle());
		const bool loaded = ref && ref->Is3DLoaded() && !ref->IsDisabled() && !ref->IsDeleted();
		const bool same = loaded && (ref->GetParentCell() == player->GetParentCell() || (ref->GetWorldspace() && ref->GetWorldspace() == player->GetWorldspace()));
		const float dist = loaded ? player->GetPosition().GetDistance(ref->GetPosition()) : 0.0f;
		if (mp::CloseContainer(loaded, same, dist, ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME))) {
			logger::info("menus: the container menu closes: its container {} ({})", ref ? std::format("{:08X}", ref->GetFormID()) : std::string("(none)"),
				!loaded ? "not loaded" : !same ? "in another cell" : std::format("{:.0f} away", dist));
			if (auto* q = RE::UIMessageQueue::GetSingleton()) {
				q->AddMessage(RE::ContainerMenu::MENU_NAME, RE::UI_MESSAGE_TYPE::kHide, nullptr);
			}
			g_nextCheck = now + std::chrono::seconds(1);
		}
	}
}
