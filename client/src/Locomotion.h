#pragma once

namespace shieldkin::locomotion
{
	// Hooks Actor's IPostAnimationChannelUpdateFunctor (VTABLE_Character[9], slot 1): it runs after
	// the engine pushes its own channel values (Speed, Direction, ...) into an actor's graph and
	// before the graph evaluates. Writing replicas' locomotion there means the walk cycle uses our
	// values every frame; written anywhere else, the engine resets Speed to 0 (measured) -> sliding.
	void Install();

	// Game thread: the locomotion values a replica's graph should run with (units/s, 0..1 clockwise).
	void Set(RE::FormID a_actor, float a_speed, float a_direction);
	void Clear(RE::FormID a_actor);

	// Diagnostics: hook calls and replica writes since the last call.
	std::pair<std::uint32_t, std::uint32_t> TakeCounts();
}
