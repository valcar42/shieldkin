// Shared world state payload tests (sk/net/World.h). Asserts stay on in Release builds.
#undef NDEBUG
#include "sk/net/Protocol.h"
#include "sk/net/World.h"

#include <cassert>
#include <cmath>
#include <cstdio>

using namespace sk::net;

int main()
{
	// 1. Every state round-trips through its payload and a ModEvent's encoding.
	const std::pair<std::string_view, world::State> states[] = {
		{ world::kSetOpen, { 0x000945B8, 0, 0 } },  // the keep's bridge, lowered
		{ world::kDoor, { 0x000938F2, 1, 0 } },     // a hinged door, open and unlocked
		{ world::kDoor, { 0x0003FA69, 2, 1 } },     // a chest, locked
		{ world::kRotor, { 0x000AA8CB, 3, 0 } },    // a pillar at its third face
		{ world::kSolved, { 0x0004E2B9, 1, 0 } },   // Bleak Falls' claw door
	};
	for (const auto& [name, s] : states) {
		ModEvent   m{ 2, kBroadcast, std::string(world::kWorldNs), std::string(name), world::ToPayload(name, s) };
		const auto bytes = Encode(m);
		const auto back = DecodeModEvent(bytes.data(), bytes.size());
		assert(back && back->ns == world::kWorldNs && back->name == name && world::IsState(back->name));
		const auto d = world::FromPayload(back->name, back->payload);
		assert(d && d->form == s.form && d->a == s.a && (name != world::kDoor || d->b == s.b));
	}
	// 2. Quests.cpp's own SetOpen payload ("%08X %d") is the same format.
	assert(world::FromPayload(world::kSetOpen, "00090A05 1")->a == 1);
	// 3. Junk and out-of-range values are refused; a follow isn't a state.
	assert(!world::FromPayload(world::kDoor, "000938F2 3 0") && !world::FromPayload(world::kDoor, "000938F2 1"));
	assert(!world::FromPayload(world::kRotor, "000AA8CB 0") && !world::FromPayload(world::kSetOpen, "zz 1"));
	assert(!world::FromPayload(world::kSolved, "00000000") && !world::IsState(world::kFollow));
	// 3b. A door an NPC opened carries an "n" (server --door-facts); a player's has none; the lock/open values are read the same.
	{
		const auto npc = world::ToPayload(world::kDoor, { 0x000E29CA, 1, 0, true });
		assert(npc == "000E29CA 1 0 n");
		const auto d = world::FromPayload(world::kDoor, npc);
		assert(d && d->npc && d->a == 1 && d->b == 0);
		const auto p = world::FromPayload(world::kDoor, world::ToPayload(world::kDoor, { 0x000E29CA, 0, 1 }));
		assert(p && !p->npc && p->a == 0 && p->b == 1);
		assert(!world::FromPayload(world::kDoor, "000E29CA 1 0 x")->npc);
	}
	// 4. A follow round-trips; one without both doors is refused.
	const auto f = world::FollowFromPayload(world::ToPayload(world::Follow{ 0x0005DF01, 0x000F8237 }));
	assert(f && f->door == 0x0005DF01 && f->arrival == 0x000F8237);
	assert(!world::FollowFromPayload("0005DF01") && !world::FollowFromPayload("0005DF01 00000000"));
	// 5. Followers are spread: slot 0 on the spot, every other slot a distinct spot ahead, none on another's.
	assert(world::FollowerOffset(0).forward == 0.0f && world::FollowerOffset(0).right == 0.0f);
	for (int i = 1; i < 6; ++i) {
		for (int j = 0; j < i; ++j) {
			const auto a = world::FollowerOffset(i), b = world::FollowerOffset(j);
			assert(std::hypot(a.right - b.right, a.forward - b.forward) >= 60.0f);
		}
		assert(world::FollowerOffset(i).forward > 0.0f);
	}
	// 6. A follower is moved only when nothing holds them.
	assert(world::Free({}) && !world::Free({ .menu = true }) && !world::Free({ .combat = true }) && !world::Free({ .held = true }) && !world::Free({ .loading = true }));
	assert(world::Why({ .combat = true }) == "in combat" && world::Why({}) == "free");
	assert(!world::Free({ .playing = true }) && world::Why({ .playing = true }) == "on a trained stretch");
	// 7. A trip pulls only those near the door it went through, in its space; range 0 is the old behaviour (anyone).
	assert(world::WithinFollowRange(true, 100.0f, world::kDefaultFollowRange) && world::WithinFollowRange(true, 4096.0f, world::kDefaultFollowRange));
	assert(!world::WithinFollowRange(true, 4097.0f, world::kDefaultFollowRange) && !world::WithinFollowRange(true, 45000.0f, world::kDefaultFollowRange));
	assert(!world::WithinFollowRange(false, 10.0f, world::kDefaultFollowRange));  // (another worldspace or cell: never near)
	assert(world::WithinFollowRange(false, 1.0e6f, 0.0f) && world::WithinFollowRange(true, 1.0e6f, 0.0f));
	std::puts("world: ok");
	return 0;
}
