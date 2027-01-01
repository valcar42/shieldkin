#include "Frame.h"
#include "Watchdog.h"

#include <atomic>

namespace shieldkin::frame
{
	namespace
	{
		std::function<void(float)> g_onFrame;
		std::atomic<float>         g_rate{ 0.0f };

		struct PlayerUpdateHook
		{
			static void thunk(RE::PlayerCharacter* a_this, float a_delta)
			{
				watchdog::Beat();
				watchdog::Where("engine: PlayerCharacter::Update");
				func(a_this, a_delta);
				static std::uint32_t frames = 0;
				static auto          windowStart = std::chrono::steady_clock::now();
				++frames;
				if (const auto now = std::chrono::steady_clock::now(); now - windowStart >= std::chrono::seconds(5)) {
					g_rate = frames / std::chrono::duration<float>(now - windowStart).count();
					frames = 0;
					windowStart = now;
				}
				if (g_onFrame) {
					g_onFrame(a_delta);
				}
				watchdog::Where("engine: after our frame");
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};
	}

	void Install(std::function<void(float)> a_onFrame)
	{
		g_onFrame = std::move(a_onFrame);
		REL::Relocation<std::uintptr_t> vtbl{ RE::VTABLE_PlayerCharacter[0] };
		PlayerUpdateHook::func = vtbl.write_vfunc(REL::Module::IsVR() ? 0xAF : 0xAD, PlayerUpdateHook::thunk);
		logger::info("frame: PlayerCharacter::Update hook installed");
	}

	float Rate() { return g_rate; }
}
