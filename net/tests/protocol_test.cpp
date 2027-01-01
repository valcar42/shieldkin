// Tests must assert in every build type (the runner builds Release, which defines NDEBUG).
#undef NDEBUG
#include "sk/net/Protocol.h"

#include <cassert>
#include <cmath>
#include <cstdio>

using namespace sk::net;

static float QuatAngleError(Quat a, Quat b)
{
	const float dot = std::fabs(a.x * b.x + a.y * b.y + a.z * b.z + a.w * b.w);
	return 2.0f * std::acos(std::min(1.0f, dot)) * 57.2958f;  // degrees
}

int main()
{
	// Quaternion packing: worst-case error across a sweep must stay under 0.25 degrees.
	float worst = 0.0f;
	for (int i = 0; i < 20000; ++i) {
		const float a = i * 0.618f, b = i * 0.271f, c = i * 0.137f;
		Quat q{ std::sin(a) * std::cos(b), std::sin(a) * std::sin(b), std::cos(a) * std::sin(c), std::cos(a) * std::cos(c) };
		const float n = std::sqrt(q.x * q.x + q.y * q.y + q.z * q.z + q.w * q.w);
		q = { q.x / n, q.y / n, q.z / n, q.w / n };
		worst = std::max(worst, QuatAngleError(q, UnpackQuat(PackQuat(q))));
	}
	std::printf("quat pack worst error: %.4f deg\n", worst);
	assert(worst < 0.25f);

	// Pose round trip.
	Pose p;
	p.playerId = 7;
	p.tick = 1234;
	p.space = 0x0000003C;  // Tamriel
	p.rootPos = { 1.5f, -2.25f, 300.0f };
	p.rootYaw = 0.75f;
	p.hmd = { { 0.01f, -0.02f, 1.65f }, { 0, 0, 0, 1 } };
	p.right.pos = { 0.3f, 0.4f, 1.1f };
	p.fingers[3] = 200;
	const auto bytes = Encode(p);
	const auto back = DecodePose(bytes.data(), bytes.size());
	assert(back && back->playerId == 7 && back->tick == 1234 && back->space == 0x3C && back->fingers[3] == 200);
	assert(std::fabs(back->hmd.pos.z - 1.65f) < 0.001f && std::fabs(back->right.pos.y - 0.4f) < 0.001f);
	std::printf("pose bytes: %zu\n", bytes.size());

	// Truncated input must fail cleanly.
	assert(!DecodePose(bytes.data(), bytes.size() - 3));

	ModEvent e{ 1, kBroadcast, "MyMod", "camp", R"({"x":1})" };
	const auto eb = Encode(e);
	const auto eback = DecodeModEvent(eb.data(), eb.size());
	assert(eback && eback->ns == "MyMod" && eback->payload == R"({"x":1})");
	// Hello carries the host request; NPC batches round-trip with yaw within 0.01 rad.
	Hello h{ kProtocolVersion, "b", "n", Runtime::kBot, false, true };
	const auto hb = Encode(h);
	const auto hback = DecodeHello(hb.data(), hb.size());
	assert(hback && !hback->requestHost && hback->observer && hback->runtime == Runtime::kBot);
	NpcBatch nb{ 99, 0x3C, { { 0x0001A67C, { 1.0f, 2.0f, 3.0f }, -3.1f, kNpcDead | kNpcCombat, 0x000D1E4A }, { 0x00013B9A, {}, 1.0f, 0, 0 } } };
	const auto nbb = Encode(nb);
	const auto nback = DecodeNpcBatch(nbb.data(), nbb.size());
	assert(nback && nback->tick == 99 && nback->space == 0x3C && nback->npcs.size() == 2 && nback->npcs[0].formId == 0x0001A67C);
	assert(std::fabs(nback->npcs[0].yaw + 3.1f) < 0.01f && nback->npcs[0].flags == (kNpcDead | kNpcCombat) && nback->npcs[0].furniture == 0x000D1E4A);
	assert(!DecodeNpcBatch(nbb.data(), nbb.size() - 1));
	std::printf("npc batch bytes for 2: %zu (%zu per npc)\n", nbb.size(), (nbb.size() - 12) / 2);
	const auto hi = Encode(HostInfo{ 5 });
	assert(DecodeHost(hi.data(), hi.size())->hostId == 5);
	const auto ob = Encode(NpcOwned{ { 1u, 0x0001348Cu } });
	const auto oback = DecodeNpcOwned(ob.data(), ob.size());
	assert(oback && oback->formIds.size() == 2 && oback->formIds[1] == 0x0001348C && !DecodeNpcOwned(ob.data(), ob.size() - 1));
	// Spawns: NetId range is disjoint from form ids; kit round-trips.
	const auto nid = MakeNetId(7, 513);
	assert(IsNetId(nid) && !IsNetId(0x0001348C) && !IsNetId(0xFF000DF6) && (nid >> 16 & 0xFF) == 7 && (nid & 0xFFFF) == 513);
	Spawn sp{ nid, 0x0003DEED, 0x3C, { 1, 2, 3 }, 1.0f, { 0x0001396B, 0x000139B7 } };
	const auto sb = Encode(sp);
	const auto sback = DecodeSpawn(sb.data(), sb.size());
	assert(sback && sback->netId == nid && sback->base == 0x0003DEED && sback->items.size() == 2 && sback->items[1] == 0x000139B7);
	assert(!DecodeSpawn(sb.data(), sb.size() - 1));
	const auto db = Encode(Despawn{ nid });
	assert(DecodeDespawn(db.data(), db.size())->netId == nid);
	const auto qb = Encode(QuestStage{ 0x0003372B, 10, 42 });
	const auto qback = DecodeQuestStage(qb.data(), qb.size());
	assert(qback && qback->quest == 0x0003372B && qback->stage == 10 && qback->seq == 42 && !DecodeQuestStage(qb.data(), qb.size() - 1));

	// World state (divergence): the tower wall's report, and the watch list.
	WorldState ws{ 9, 0x3C, {}, { { 0x000D0593, 40 } }, WorldState::kMove | WorldState::kLook, true, 0.5f };
	ws.refs.push_back({ 0x0006CF54, WorldRef::kLoaded, 0, 0xDEADBEEF, 0, { PackWorld(14990.0f), PackWorld(-83297.0f), PackWorld(9000.0f) }, "Tower" });
	const auto wb = Encode(ws);
	const auto wback = DecodeWorldState(wb.data(), wb.size());
	assert(wback && wback->seq == 9 && wback->refs.size() == 1 && wback->refs[0].pose == 0xDEADBEEF && wback->refs[0].name == "Tower");
	assert(wback->refs[0].pos[1] * kWorldStep == -83296.0f && wback->quests[0].second == 40 && wback->essential && !DecodeWorldState(wb.data(), wb.size() - 1));
	const auto wwb = Encode(WorldWatch{ { 0x0006CF54, 0x0010757D } });
	assert(DecodeWorldWatch(wwb.data(), wwb.size())->refs[1] == 0x0010757D);
	std::printf("protocol tests: OK\n");
	return 0;
}
