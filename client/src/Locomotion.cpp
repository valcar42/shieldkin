#include "Locomotion.h"

#include <atomic>
#include <map>
#include <mutex>

namespace shieldkin::locomotion
{
	namespace
	{
		struct Values
		{
			float speed{ 0.0f }, direction{ 0.0f };
		};

		std::mutex                   g_lock;  // the callback may run on animation job threads
		std::map<RE::FormID, Values> g_values;
		std::atomic<std::uint32_t>   g_calls{ 0 }, g_writes{ 0 };
		std::atomic<std::ptrdiff_t>  g_offset{ -1 };  // interface -> Actor, found at runtime (VR layout differs)

		RE::Actor* ActorFrom(void* a_functor)
		{
			static const std::uintptr_t charVtbl = REL::Relocation<std::uintptr_t>{ RE::VTABLE_Character[0] }.address();
			std::ptrdiff_t off = g_offset;
			if (off < 0) {
				for (std::ptrdiff_t cand : { 0xD8, 0xE0, 0xE8, 0xF0 }) {
					if (*reinterpret_cast<std::uintptr_t*>(static_cast<std::byte*>(a_functor) - cand) == charVtbl) {
						g_offset = off = cand;
						logger::info("locomotion: IPostAnimationChannelUpdateFunctor is at Actor+0x{:X}", cand);
						break;
					}
				}
				if (off < 0) {
					return nullptr;  // not a Character (e.g. PlayerCharacter shares the interface)
				}
			}
			auto* actor = reinterpret_cast<RE::Actor*>(static_cast<std::byte*>(a_functor) - off);
			return *reinterpret_cast<std::uintptr_t*>(actor) == charVtbl ? actor : nullptr;
		}

		struct PostChannelHook
		{
			static void thunk(void* a_this)
			{
				func(a_this);
				++g_calls;
				auto* actor = ActorFrom(a_this);
				if (!actor) {
					return;
				}
				Values v;
				{
					std::scoped_lock l(g_lock);
					auto             it = g_values.find(actor->GetFormID());
					if (it == g_values.end()) {
						return;
					}
					v = it->second;
				}
				actor->SetGraphVariableFloat("Speed", v.speed);
				actor->SetGraphVariableFloat("Direction", v.direction);
				++g_writes;
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};
	}

	void Install()
	{
		REL::Relocation<std::uintptr_t> vtbl{ RE::VTABLE_Character[9] };
		PostChannelHook::func = vtbl.write_vfunc(1, PostChannelHook::thunk);
		logger::info("locomotion: post-animation-channel hook installed");
	}

	void Set(RE::FormID a_actor, float a_speed, float a_direction)
	{
		std::scoped_lock l(g_lock);
		g_values[a_actor] = { a_speed, a_direction };
	}

	void Clear(RE::FormID a_actor)
	{
		std::scoped_lock l(g_lock);
		g_values.erase(a_actor);
	}

	std::pair<std::uint32_t, std::uint32_t> TakeCounts() { return { g_calls.exchange(0), g_writes.exchange(0) }; }
}
