// Grudges (sk/net/Grudge.h): the wire formats the server's rules speak (server-rs/src/grudges.rs quotes the same lines). Asserts stay on in Release.
#undef NDEBUG
#include "sk/net/Grudge.h"

#include <cassert>
#include <cmath>
#include <cstdio>

using namespace sk::net::grudge;

int main()
{
	// 1. a hunt as the server sends it: a survivor (a placed ref, having fled once), counters of its own, a squad of two with one counter
	const auto h = ParseHunt("3 0000003C 9000 -120 66 3.000 11 S 00039D01 000A1B2C 1 1 C res:fire:50:0003EAE9,ward:00013018 M 00037C33:c:archer 0003DE77:o:melee");
	assert(h && h->id == 3 && h->space == 0x3C && h->x == 9000.0f && h->y == -120.0f && h->z == 66.0f && std::fabs(h->yaw - 3.0f) < 1e-5f && h->band == 11);
	assert(h->survBase == 0x00039D01 && h->survRef == 0x000A1B2C && h->fled && h->cautious == 1);
	assert(h->counters.size() == 2 && h->counters[0].kind == "res" && h->counters[0].element == "fire" && h->counters[0].grade == 50 && h->counters[0].form == 0x0003EAE9);
	assert(h->counters[1].kind == "ward" && h->counters[1].form == 0x00013018);
	assert(h->members.size() == 2 && h->members[0].base == 0x00037C33 && h->members[0].counter && h->members[0].tag == "archer" && !h->members[1].counter);

	// 2. a survivor that was a spawn has no ref; no counters and no squad are "-"
	const auto s = ParseHunt("4 0000003C 100 200 0 0.500 5 S 00039D01 00000000 0 0 C - M -");
	assert(s && s->survRef == 0 && !s->fled && s->counters.empty() && s->members.empty());

	// 3. junk is refused whole (the game never half-places a hunt)
	for (const char* bad : { "", "x", "3 0000003C 1 2 3 0 11 S 00039D01 000A1B2C 1 1 C - M", "3 0000003C 1 2 3 0 0 S 00039D01 000A1B2C 1 1 C - M -", "0 0000003C 1 2 3 0 5 S 00039D01 0 0 0 C - M -",
	                         "3 0000003C 1 2 3 0 5 S 00000000 0 0 0 C - M -", "3 0000003C 1 2 3 0 5 S 00039D01 0 0 0 C res:fire:50 M -", "3 0000003C 1 2 3 0 5 S 00039D01 0 0 0 C bogus:00013018 M -",
	                         "3 0000003C 1 2 3 0 5 S 00039D01 0 0 0 C - M 00037C33:x:archer", "3 0000003C 1 2 3 0 5 S 00039D01 0 0 0 C ward:0 M -" }) {
		assert(!ParseHunt(bad));
	}

	// 4. the roster everyone is told
	const auto r = ParseRoster("3 FF000001:00039D01:o,FF000002:00037C33:c,FF000003:0003DE77:o");
	assert(r && r->hunt == 3 && r->entries.size() == 3 && r->entries[0].netId == 0xFF000001 && r->entries[0].base == 0x00039D01 && !r->entries[0].counter && r->entries[1].counter);
	assert(!ParseRoster("3") && !ParseRoster("0 FF000001:00039D01:o") && !ParseRoster("3 FF000001:00039D01") && !ParseRoster("3 zz:00039D01:o"));

	// 5. what a game says: the survivor and the placing
	assert(Surv(0x000A1B2C, 0x00039D01, 8, kPlaced | kExterior, 100.4f, -200.6f, 0.0f, 0x3C, true) == "000A1B2C 00039D01 8 5 100 -201 0 0000003C 1");
	assert(Placed(3, { { 0xFF000001, 0x00039D01 }, { 0xFF000002, 0x00037C33 } }) == "3 FF000001:00039D01,FF000002:00037C33");
	std::puts("grudge_test: ok");
	return 0;
}
