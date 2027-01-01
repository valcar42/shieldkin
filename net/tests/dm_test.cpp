// DM Lite wire format and prefab kits (sk/net/Dm.h, sk/net/Kit.h). Asserts stay on in Release builds.
#undef NDEBUG
#include "sk/net/Dm.h"
#include "sk/net/Kit.h"

#include <cassert>
#include <cmath>
#include <cstdio>
#include <fstream>
#include <sstream>

using namespace sk::net;

static std::string Slurp(const std::string& a_path)
{
	std::ifstream     f(a_path);
	std::stringstream ss;
	ss << f.rdbuf();
	return ss.str();
}

int main()
{
	// 1. Orders as the server writes them (server-rs/src/dm.rs).
	{
		auto a = dm::ParseOrder("5 2 1 summon enemy 0003DE56 3 3C 100.00 200.00 300.00 1.50", true);
		assert(a && a->jid == 5 && a->by == 2 && a->fresh && a->kind == "summon");
		auto s = dm::ParseSummon(a->args);
		assert(s && !s->ally && s->base == 0x0003DE56 && s->count == 3 && s->space == 0x3C && s->x == 100.0f && s->yaw == 1.5f);
		assert(dm::Format(*s) == a->args);
		auto r = dm::ParseOrder("7 kill FE010003", false);
		assert(r && r->jid == 7 && r->kind == "kill" && r->args == "FE010003");
		assert(!dm::ParseOrder("x", true) && !dm::ParseOrder("5 2", true));
	}
	// 2. Portal and camp payloads round-trip.
	{
		dm::Portal p{ "gate", true, { 0x3C, 1, 2, 3 }, { 0x1A2B3, -4, 5.5f, 6 } };
		auto       back = dm::ParsePortal(dm::Format(p));
		assert(back && back->name == "gate" && back->oneWay && back->b.space == 0x1A2B3 && back->b.x == -4.0f && back->b.y == 5.5f);
		dm::Camp c{ "bandit", 0x3C, 10, 20, 30, 0.5f, { { 0x800DE, 1, 2, 3, 0.1f }, { 0x35F4B, 4, 5, 6, 0.2f } } };
		auto     cb = dm::ParseCamp(dm::Format(c));
		assert(cb && cb->kit == "bandit" && cb->pieces.size() == 2 && cb->pieces[1].base == 0x35F4B && cb->pieces[1].z == 6.0f);
		assert(!dm::ParseCamp("bandit 3C 0 0 0 0 2 000800E2 0 0 0 0"));  // fewer pieces than it says
	}
	// 3. The JSON reader and kit parsing.
	{
		assert(kit::ParseJson(R"({"a":[1,2.5,-3e2,true,null,"x\"y"],"b":{}})").has_value());
		assert(!kit::ParseJson("{\"a\":") && !kit::ParseJson("[1,2") && !kit::ParseJson("{} extra"));
		std::string err;
		assert(!kit::ParseKit(R"({"pieces":[]})", &err) && err == "no pieces");
		assert(!kit::ParseKit(R"({"pieces":[{"base":"zz"}]})", &err));
		auto k = kit::ParseKit(R"({"name":"T","max_slope":20,"pieces":[{"base":"000800DE","x":10,"y":20,"yaw":90,"snap":false}]})");
		assert(k && k->name == "T" && k->maxSlope == 20.0f && k->pieces.size() == 1 && !k->pieces[0].snap);
	}
	// 4. Layout: x right, y forward, yaw clockwise from the kit's heading.
	{
		kit::Kit k;
		k.pieces = { { 0x1, 100, 0, 0, 90, true }, { 0x2, 0, 100, 5, 0, false } };
		const float pi = 3.14159265f;
		auto        north = kit::Layout(k, 1000, 2000, 50, 0.0f);  // heading north (+y)
		assert(std::fabs(north[0].x - 1100) < 0.01f && std::fabs(north[0].y - 2000) < 0.01f);  // right = +x
		assert(std::fabs(north[1].x - 1000) < 0.01f && std::fabs(north[1].y - 2100) < 0.01f);  // forward = +y
		assert(std::fabs(north[0].yaw - pi / 2) < 1e-4f && north[1].lift == 5.0f && !north[1].snap);
		auto east = kit::Layout(k, 0, 0, 0, pi / 2);  // heading east: forward = +x, right = -y
		assert(std::fabs(east[1].x - 100) < 0.01f && std::fabs(east[0].y + 100) < 0.01f);
		// slope: 10 units of rise over a 100-unit run is about 5.7 degrees; a missing sample is skipped
		const float s = kit::SlopeDegrees({ { 100, 10 }, { 100, NAN }, { 100, 0 } }, 0.0f);
		assert(std::fabs(s - 5.71f) < 0.05f);
	}
	// 5. The starter kits shipped in client/kits are valid, within the server's limits, and use real base ids.
	{
		for (const char* name : { "bandit", "hunter" }) {
			const std::string text = Slurp(std::string(KITS_DIR) + "/" + name + ".json");
			std::string       err;
			auto              k = kit::ParseKit(text, &err);
			assert(k && "starter kit must parse");
			assert(k->pieces.size() >= 8 && k->pieces.size() <= kit::kMaxPieces);
			for (auto& p : k->pieces) assert((p.base >> 24) == 0 && std::fabs(p.x) < k->radius && std::fabs(p.y) < k->radius);
			std::printf("kit %s: %s, %zu pieces\n", name, k->name.c_str(), k->pieces.size());
		}
	}
	std::puts("dm_test: ok");
	return 0;
}
