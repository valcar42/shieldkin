#pragma once

#include <algorithm>
#include <cassert>
#include <cmath>
#include <format>
#include <string>
#include <string_view>

/**
 * Pure-logic helpers with no RE::/SKSE:: usage, so the `test-linux` and
 * `test-windows` presets can unit-test them without CommonLibSSE.
 * See test/ExampleTests.cpp.
 */
namespace ShieldKin
{

	[[nodiscard]] inline std::string FormatVersion(int major, int minor, int patch)
	{
		return std::format("{}.{}.{}", major, minor, patch);
	}

	// Returns a view of `s` with leading and trailing ASCII whitespace removed.
	// The result views into `s`'s buffer, so the caller must keep that buffer alive
	// for as long as the returned view is used (do not pass a temporary std::string).
	[[nodiscard]] inline std::string_view TrimWhitespace(std::string_view s)
	{
		const auto first = s.find_first_not_of(" \t\r\n");
		if (first == std::string_view::npos) {
			return {};
		}
		return s.substr(first, s.find_last_not_of(" \t\r\n") - first + 1);
	}

	[[nodiscard]] inline constexpr unsigned char AsciiToLower(unsigned char c) noexcept
	{
		return (c >= 'A' && c <= 'Z') ? static_cast<unsigned char>(c + ('a' - 'A')) : c;
	}

	// Case-insensitive ASCII string comparison (useful for config keys/values).
	[[nodiscard]] inline bool CaseInsensitiveEqual(std::string_view a, std::string_view b)
	{
		return std::ranges::equal(
			a, b,
			[](unsigned char x, unsigned char y) { return AsciiToLower(x) == AsciiToLower(y); });
	}

	// Sanitises a (typically config-sourced) float: returns `defaultVal` when `value` is
	// non-finite or below `minVal`, clamps to `maxVal` when above, otherwise returns `value`.
	// Precondition: minVal <= defaultVal <= maxVal — these are caller-supplied bounds
	// (normally constants), checked by assert in debug builds.
	[[nodiscard]] inline float ClampOrDefault(float value, float defaultVal, float minVal, float maxVal)
	{
		assert(minVal <= defaultVal && defaultVal <= maxVal);
		if (!std::isfinite(value) || value < minVal) {
			return defaultVal;
		}
		if (value > maxVal) {
			return maxVal;
		}
		return value;
	}

	// A runtime body whose 3D the engine is still loading (a QueuedCharacter/QueuedHead on a worker thread) must not be
	// disabled or deleted yet: the head loader then reads a freed face-gen node (m6ak; m9c SkyrimVR.exe+0664E90). It may
	// go once its 3D is in, or after `maxWaitMs` (a load that never finishes mustn't pin it for ever).
	[[nodiscard]] constexpr bool MayRemoveBody(bool spawning, bool is3DLoaded, long long ageMs, long long maxWaitMs = 5000) noexcept
	{
		return !spawning || is3DLoaded || ageMs >= maxWaitMs;
	}

	// A removed (disabled) body is marked deleted only once the engine has taken its 3D down, and not before `minMs`.
	// SetDelete on an actor whose 3D is still in frees its Havok wrappers while the bodies stay in the physics world, and the
	// next step's character-collision handler (vtable 0x1416EABB8, fn 0x140712360, reached from the character controllers'
	// per-contact rules) calls through the freed wrapper of whoever was touching it: gym 1117-0543 Freya (a jump to garbage
	// from the player proxy's processConstraints, +0E44462) and 1117-0821 all three games at once (+07123AB, Delphine touching a body),
	// each in the same second the server restart removed the bodies with Disable + SetDelete in one frame (ragdoll-stress S4:
	// the console's disable + markfordelete on a live actor crashed 4 of 4, Papyrus Disable then Delete 0 of 46).
	[[nodiscard]] constexpr bool MayDeleteRetired(bool is3DLoaded, long long ageMs, long long minMs = 2000) noexcept
	{
		return ageMs >= minMs && !is3DLoaded;
	}

	// A remote player's body belongs in our game only while they are in our space (the same worldspace, or the same
	// interior cell: positions mean nothing across spaces, so a pose from another one would put the body tens of
	// kilometres off) and within the loaded area. `far` to stop having one, `near` to start again (hysteresis).
	[[nodiscard]] constexpr bool BodyWanted(bool sameSpace, float distance, bool alreadyAway, float nearDist, float farDist) noexcept
	{
		return sameSpace && distance <= (alreadyAway ? nearDist : farDist);
	}

	// How long a player's body waits before being placed again after being remade `recentRemakes` times without staying
	// live for a while: baseMs, doubling each time, up to maxMs. A body that keeps stranding (a space the engine won't
	// load, a stale pose) then costs a spawn every 30 s, not one every frame (m7h: 188 remakes in 5 s, then a hung game).
	[[nodiscard]] constexpr long long RemakeGapMs(unsigned recentRemakes, long long baseMs = 2000, long long maxMs = 30000) noexcept
	{
		long long gap = baseMs;
		for (unsigned i = 0; i < recentRemakes && gap < maxMs; ++i) {
			gap *= 2;
		}
		return gap < maxMs ? gap : maxMs;
	}

}  // namespace ShieldKin
