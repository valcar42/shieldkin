// Party call payload tests. Asserts stay on in Release builds.
#undef NDEBUG
#include "sk/net/PartyCall.h"
#include "sk/net/Protocol.h"

#include <cassert>
#include <cmath>
#include <cstdio>

using namespace sk::net;

int main()
{
	// 1. Every call round-trips through the payload, and through a ModEvent's encoding.
	for (std::size_t k = 0; k < party::kCalls.size(); ++k) {
		party::Call c{ static_cast<int>(k), 1234.0f, -81500.0f, 8200.0f, -1.571f, 0x000ABCDEu };
		ModEvent    m{ 3, kBroadcast, std::string(party::kPartyNs), std::string(party::kPartyCall), party::ToPayload(c) };
		const auto  bytes = Encode(m);
		const auto  back = DecodeModEvent(bytes.data(), bytes.size());
		assert(back && back->ns == party::kPartyNs && back->name == party::kPartyCall);
		const auto d = party::FromPayload(back->payload);
		assert(d && d->kind == c.kind && d->target == c.target);
		assert(std::fabs(d->x - c.x) < 0.6f && std::fabs(d->y - c.y) < 0.6f && std::fabs(d->heading - c.heading) < 1e-3f);
	}
	// 2. The vocabulary is party.py's (the order is the brain's call action - 1).
	assert(party::CallIndex("wait") == 0 && party::CallIndex("medic") == 8 && party::CallIndex("errand") == 10);
	// 3. Junk is refused.
	assert(!party::FromPayload("shout 1 2 3 0 0"));
	assert(!party::FromPayload("wait 1 2"));
	std::puts("partycall: ok");
	return 0;
}
