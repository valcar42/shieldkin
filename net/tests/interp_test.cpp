// Snapshot interpolation tests. Asserts stay on in Release builds.
#undef NDEBUG
#include "sk/net/Interp.h"
#include "sk/net/WorldWarp.h"

#include <cassert>
#include <cmath>
#include <cstdio>
#include <random>

using namespace sk::net;

static Pose At(std::uint32_t tick, float x, float yaw = 0.0f)
{
	Pose p;
	p.tick = tick;
	p.rootPos = { x, 0.0f, 0.0f };
	p.rootYaw = yaw;
	return p;
}

int main()
{
	// 1. Jittery arrivals of a constant-speed walk (100 units/s) render smoothly and on time.
	{
		SnapshotBuffer buf;
		std::mt19937   rng(42);
		std::uniform_real_distribution<double> jitter(0.0, 0.040);  // up to 40 ms of network jitter
		const double latency = 0.030;
		float worstErr = 0.0f, worstStep = 0.0f, prevX = -1.0f;
		std::uint32_t next = 0;
		for (double now = 0.0; now < 5.0; now += 1.0 / 90.0) {  // 90 Hz render
			while (next / kPoseHz + latency + jitter(rng) <= now) {
				const std::uint32_t t = next++;
				buf.Push(At(t, t / kPoseHz * 100.0f), t / kPoseHz + latency + jitter(rng) * 0.5);
			}
			if (buf.Empty() || now < 0.5) {
				continue;
			}
			const auto s = buf.Sample(now);
			// Expected: sender time = now - latency(min path) - delay
			const float expect = static_cast<float>((now - latency - SnapshotBuffer::kDelay) * 100.0);
			worstErr = std::max(worstErr, std::fabs(s.pose.rootPos.x - expect));
			if (prevX >= 0.0f) {
				worstStep = std::max(worstStep, std::fabs((s.pose.rootPos.x - prevX) - 100.0f / 90.0f));
			}
			prevX = s.pose.rootPos.x;
			assert(!s.extrapolated);
			assert(std::fabs(s.velocity.x - 100.0f) < 0.5f);
		}
		std::printf("jitter: worst position error %.2f units, worst frame-step deviation %.3f units\n", worstErr, worstStep);
		assert(worstErr < 3.0f);    // < ~4 cm behind/ahead of ideal
		assert(worstStep < 0.25f);  // no visible stutter between 90 Hz frames
	}

	// 2. Out-of-order and duplicate packets are tolerated.
	{
		SnapshotBuffer buf;
		buf.Push(At(0, 0.0f), 0.0);
		buf.Push(At(2, 20.0f), 2 / kPoseHz);
		buf.Push(At(1, 10.0f), 2 / kPoseHz);  // late
		buf.Push(At(1, 10.0f), 2 / kPoseHz);  // duplicate
		const auto s = buf.Sample(1.5 / kPoseHz + SnapshotBuffer::kDelay);
		assert(std::fabs(s.pose.rootPos.x - 15.0f) < 0.01f);
	}

	// 3. A gap is extrapolated briefly, then held with zero velocity (no walking off forever).
	{
		SnapshotBuffer buf;
		for (std::uint32_t t = 0; t < 10; ++t) {
			buf.Push(At(t, t * 10.0f), t / kPoseHz);
		}
		const double last = 9 / kPoseHz + SnapshotBuffer::kDelay;
		const auto   brief = buf.Sample(last + 0.1);
		assert(brief.extrapolated && brief.pose.rootPos.x > 90.0f && brief.velocity.x > 0.0f);
		const auto held = buf.Sample(last + 2.0);
		assert(held.extrapolated && held.velocity.x == 0.0f);
		assert(std::fabs(held.pose.rootPos.x - (90.0f + 450.0f * static_cast<float>(SnapshotBuffer::kMaxExtrapolate))) < 0.5f);
	}

	// 4. Yaw interpolates across the +-pi seam the short way.
	{
		SnapshotBuffer buf;
		buf.Push(At(0, 0.0f, 3.10f), 0.0);
		buf.Push(At(1, 0.0f, -3.10f), 1 / kPoseHz);
		const auto s = buf.Sample(0.5 / kPoseHz + SnapshotBuffer::kDelay);
		assert(std::fabs(std::fabs(WrapAngle(s.pose.rootYaw)) - 3.14159f) < 0.01f);
	}

	// 5. Sender restart (tick resets) clears the buffer instead of freezing.
	{
		SnapshotBuffer buf;
		for (std::uint32_t t = 1000; t < 1100; ++t) {
			buf.Push(At(t, 5.0f), t / kPoseHz);
		}
		buf.Push(At(0, 77.0f), 1100 / kPoseHz);
		assert(buf.Newest().tick == 0 && buf.Sample(1101 / kPoseHz).pose.rootPos.x == 77.0f);
	}

	// 6. Heading convention: a yaw-only quaternion of -h about +Z faces Skyrim heading h.
	for (float h : { 0.0f, 0.7f, 1.5708f, -2.5f }) {
		const Quat q{ 0.0f, 0.0f, std::sin(-h * 0.5f), std::cos(-h * 0.5f) };
		const Vec3 f = Rotate(q, { 0.0f, 1.0f, 0.0f });
		assert(std::fabs(f.x - std::sin(h)) < 1e-4f && std::fabs(f.y - std::cos(h)) < 1e-4f && std::fabs(f.z) < 1e-4f);
	}

	// 7. Body-local frame: facing east (h = 90 deg), forward is +x and right is -y; round trip.
	{
		const float h = 1.5707963f;
		const Vec3  fw = ToWorld({ 0.0f, 1.0f, 0.0f }, h), rt = ToWorld({ 1.0f, 0.0f, 0.0f }, h);
		assert(std::fabs(fw.x - 1.0f) < 1e-5f && std::fabs(fw.y) < 1e-5f);
		assert(std::fabs(rt.x) < 1e-5f && std::fabs(rt.y + 1.0f) < 1e-5f);
		const Vec3 l = ToLocal(ToWorld({ 0.3f, -0.7f, 1.2f }, -2.2f), -2.2f);
		assert(std::fabs(l.x - 0.3f) < 1e-5f && std::fabs(l.y + 0.7f) < 1e-5f && l.z == 1.2f);
		const Vec3 f2 = ToWorld({ 0.0f, 1.0f, 0.0f }, 0.7f);  // agrees with the heading convention
		assert(std::fabs(f2.x - std::sin(0.7f)) < 1e-5f && std::fabs(f2.y - std::cos(0.7f)) < 1e-5f);
	}

	// 8. A vote hold: the server's sim NPC walks (120 units/s of world time), its batches stamped with the world's time (simhost.rs
	// encode_npc_batch(world x 45), every 3rd of its 45 Hz ticks), the world held under `all` (no batch while held) or slowed under
	// `slow`. On the wall clock the replica walked on during the hold (party-talk, batch-1122-0251: Delphine 81 units) and then ran the
	// hold's length ahead of its newest snapshot (extrapolated, held, extrapolated); on the WorldClock it stands still while held, and
	// after it, as at every moment, it shows the server's NPC kDelay behind with nothing extrapolated.
	{
		struct Run
		{
			float heldMove = 0.0f;   // the most the replica moved from where it stood when the hold arrived, until the resume arrived
			int   extrapolated = 0;  // frames past the newest snapshot (from 0.5 s on)
			float worstLag = 0.0f;   // |replica - the server's NPC kDelay ago|, from 1 s after the resume
			float worstStep = 0.0f;  // the biggest move in one 90 Hz frame
		};
		const auto run = [](bool a_world, double a_factor, double a_in, double a_out) {
			const double   lat = 0.030, holdAt = 3.0, holdFor = 1.1, speed = 120.0;
			Warp           server;       // pause.rs's warp
			WorldClock     clock;        // this game's
			SnapshotBuffer buf(0.150);   // Npcs.cpp kNpcDelay
			Run            r;
			long long      lastTick = -1;
			bool           held = false, released = false, have = false;
			float          at = 0.0f, prev = 0.0f;
			for (int step = 0; step < 9 * 270; ++step) {  // 270 Hz: the server's ticks and the arrivals; the game renders every 3rd
				const double wall = step / 270.0;
				if (!held && wall >= holdAt) {
					server.Ramp(holdAt, a_factor, a_in);
					held = true;
				}
				if (!released && wall >= holdAt + holdFor) {
					server.Ramp(holdAt + holdFor, 1.0, a_out);
					released = true;
				}
				// the server sends a batch on every 3rd sim tick it runs (of its world time); it arrives lat later
				const double sent = wall - lat;
				if (sent >= 0.0) {
					const long long tick = static_cast<long long>(server.World(sent) * 45.0);
					if (tick % 3 == 0 && tick != lastTick) {
						lastTick = tick;
						buf.Push(At(static_cast<std::uint32_t>(tick), static_cast<float>(tick / 45.0 * speed)), a_world ? clock.Now(wall) : wall);
					}
				}
				// the pause and the resume arrive lat after the server sent them
				if (wall >= holdAt + lat && wall < holdAt + holdFor + lat && !clock.Held()) {
					clock.Hold(7, wall, a_factor, a_in, a_out);
				}
				if (wall >= holdAt + holdFor + lat && clock.Held()) {
					clock.Release(7, wall);
				}
				if (step % 3 != 0 || buf.Empty()) {
					continue;
				}
				const auto  s = buf.Sample(a_world ? clock.Now(wall) : wall);
				const float x = s.pose.rootPos.x;
				if (wall >= holdAt + lat && !have) {
					at = x;
					have = true;
				}
				if (have && wall < holdAt + holdFor + lat) {
					r.heldMove = (std::max)(r.heldMove, std::fabs(x - at));
				}
				if (wall > 0.5) {
					r.extrapolated += s.extrapolated ? 1 : 0;
					r.worstStep = (std::max)(r.worstStep, std::fabs(x - prev));
				}
				if (wall > holdAt + holdFor + 1.0) {
					const double world = server.World(wall - lat);  // the server's NPC as this game hears it now
					r.worstLag = (std::max)(r.worstLag, static_cast<float>(std::fabs(x - (world - 0.150) * speed)));
				}
				prev = x;
			}
			return r;
		};
		// the vote pause `all`: the wall clock is the regression, the world clock its fix
		const Run wallAll = run(false, 0.0, 0.0, 0.0);
		std::printf("vote hold on the wall clock: moved %.1f in the hold, %d frames extrapolated\n", wallAll.heldMove, wallAll.extrapolated);
		assert(wallAll.heldMove > 10.0f && wallAll.extrapolated > 20);  // (the bug: it walked on in the hold, ran ahead after it)
		const Run all = run(true, 0.0, 0.0, 0.0);
		std::printf("vote hold on the world clock: moved %.2f, %d extrapolated, lag %.1f, step %.2f\n", all.heldMove, all.extrapolated, all.worstLag, all.worstStep);
		assert(all.heldMove < 1.0f);  // party-talk's "NPCs moved 0"
		assert(all.extrapolated == 0);
		assert(all.worstLag < 8.0f);   // about a batch of walk
		assert(all.worstStep < 3.0f);  // 120 units/s at 90 Hz is 1.3 a frame: no pop
		// the vote pause `slow` (0.1, ramps 0.4 in and 0.6 out): it slows with the world, never ahead of its stream, never pops
		const Run slow = run(true, 0.1, 0.4, 0.6);
		std::printf("slow hold on the world clock: %d extrapolated, lag %.1f, step %.2f\n", slow.extrapolated, slow.worstLag, slow.worstStep);
		assert(slow.extrapolated == 0);
		assert(slow.worstLag < 8.0f);
		assert(slow.worstStep < 3.0f);
		// overlapping holds: the world goes on at the last one's end; a stuck one is let go after the backstop
		WorldClock c;
		c.Hold(1, 10.0, 0.0, 0.0, 0.0);
		c.Hold(2, 10.5, 0.0, 0.0, 0.0);
		c.Hold(1, 10.6, 0.0, 0.0, 0.0);  // (a replay of a standing one)
		c.Release(1, 11.0);
		assert(std::fabs(c.Now(11.5) - c.Now(10.0)) < 1e-9);
		c.Release(2, 12.0);
		assert(std::fabs(c.Now(13.0) - 11.0) < 1e-9 && std::fabs(c.Lost(13.0) - 2.0) < 1e-9);
		c.Hold(3, 20.0, 0.0, 0.0, 0.0);
		assert(std::fabs(c.Now(20.0 + WorldClock::kBackstopSecs + 10.0) - 28.0) < 1e-9 && !c.Held());
	}

	// 9. (r769, [Experimental] PuppetTeleportSnap; r767's finding on build 440, batch-1216-0922) the server moved Irileth 14,427 units from
	// Whiterun's gate to the fort in one stream step (one or two 45 Hz ticks): each game's buffer interpolated across it and gave the
	// jump's speed (649,215 / 324,607 units a second) to the walk; a buffer that snaps teleports shows the near side, then the far side,
	// never a point between, with the real motion's speed, and reports the jump.
	{
		const Vec3 gate{ 19312.0f, -7424.0f, -3520.0f }, fort{ 6427.0f, -13913.0f, -4988.0f };
		const auto P = [](std::uint32_t tick, Vec3 at) {
			Pose p;
			p.tick = tick;
			p.rootPos = at;
			return p;
		};
		const auto Len = [](Vec3 v) { return std::sqrt(v.x * v.x + v.y * v.y + v.z * v.z); };
		const auto Dist = [&](Vec3 a, Vec3 b) { return Len({ a.x - b.x, a.y - b.y, a.z - b.z }); };
		const auto Same = [&](Vec3 a, Vec3 b) { return Dist(a, b) < 0.01f; };
		const float jump = Dist(gate, fort);  // 14,501 (14,427 on the ground: the graph Speed's hypot gave 649,215 = 14,427 x 45)
		assert(std::fabs(std::hypot(gate.x - fort.x, gate.y - fort.y) - 14427.0f) < 1.0f && std::fabs(jump - 14501.0f) < 1.0f);
		// the bound: no walk, run or flight of the game's movement types is a teleport over one tick, nor a dragon's 3-tick flight stamped 2
		assert(!IsTeleport(P(0, {}), P(1, { 833.0f / kPoseHz, 0.0f, 0.0f })));            // Deer_Default_MT's run (the fastest on the ground)
		assert(!IsTeleport(P(0, {}), P(2, { 7400.0f * 3.0f / kPoseHz, 0.0f, 0.0f })));    // Dragon_Flying_MT's run, 3 ticks' flight stamped 2
		assert(!IsTeleport(P(0, {}), P(1, { 0.0f, 0.0f, kTeleportSlack + kTeleportSpeed / kPoseHz - 1.0f })));
		assert(IsTeleport(P(0, {}), P(1, { 0.0f, 0.0f, kTeleportSlack + kTeleportSpeed / kPoseHz + 1.0f })));
		assert(IsTeleport(P(100, gate), P(101, fort)) && IsTeleport(P(100, gate), P(102, fort)) && IsTeleport(P(100, gate), P(103, fort)));
		assert(!IsTeleport(P(100, gate), P(100 + 45 * 30, fort)));  // (30 s apart: 481 units a second, a walk's: interpolated as before)
		// a standing Irileth at the gate (15 Hz batches, every 3rd tick), then the fort two ticks after the last gate batch (the host's and
		// Freya's 324,606), and the fort on; arrivals on time (offset 0): render tick T is Sample(T / 45 + delay)
		const auto feed = [&](SnapshotBuffer& b) {
			for (std::uint32_t t = 0; t <= 99; t += 3) {
				b.Push(P(t, gate), t / kPoseHz);
			}
			for (std::uint32_t t = 101; t <= 140; t += 3) {
				b.Push(P(t, fort), t / kPoseHz);
			}
		};
		const auto at = [](SnapshotBuffer& b, double tick) { return b.Sample(tick / kPoseHz + SnapshotBuffer::kDelay); };
		// off (as before): a point between the two places with the jump's speed
		{
			SnapshotBuffer b;
			feed(b);
			const auto mid = at(b, 100.0);
			const float along = Dist(gate, mid.pose.rootPos) / jump;
			std::printf("teleport, buffer as before: at render tick 100 the sample is %.1f%% of the way, speed %.0f\n", along * 100.0f, Len(mid.velocity));
			assert(along > 0.4f && along < 0.6f && Len(mid.velocity) > 300000.0f && mid.jumpTick == 0);
		}
		// on: the near side until the far side's tick, then the far side; never between; never the jump's speed
		{
			SnapshotBuffer b(SnapshotBuffer::kDelay, true);
			feed(b);
			assert(b.SnapsTeleports());
			int nearN = 0, farN = 0;
			float worstSpeed = 0.0f;
			for (double tick = 90.1; tick <= 120.0; tick += 0.25) {  // (never exactly on a tick: the clock's rounding decides those)
				const auto s = at(b, tick);
				const bool atGate = Same(s.pose.rootPos, gate), atFort = Same(s.pose.rootPos, fort);
				assert(atGate || atFort);
				assert(atGate == (tick < 101.0));
				nearN += atGate, farN += atFort;
				worstSpeed = (std::max)(worstSpeed, Len(s.velocity));
				assert(s.jumpTick == (tick >= 101.0 ? 101u : 0u));
				if (s.jumpTick) {
					assert(Same(s.jumpFrom.rootPos, gate) && s.jumpFrom.tick == 99 && Same(s.jumpTo.rootPos, fort) && s.jumpTo.tick == 101);
					assert(std::fabs(s.jumpAgo - (tick - 101.0) / kPoseHz) < 1e-6);
				}
			}
			std::printf("teleport, buffer snapping: %d samples at the gate, %d at the fort, none between; fastest speed given %.1f\n", nearN, farN, worstSpeed);
			assert(nearN > 0 && farN > 0 && worstSpeed == 0.0f);
		}
		// past the newest snapshot right after a jump: as before, extrapolated along the jump's speed (81,000 units past the fort in
		// 0.25 s); snapping, held at the fort with no speed
		{
			SnapshotBuffer off, on(SnapshotBuffer::kDelay, true);
			for (auto* b : { &off, &on }) {
				b->Push(P(96, gate), 96 / kPoseHz);
				b->Push(P(99, gate), 99 / kPoseHz);
				b->Push(P(101, fort), 101 / kPoseHz);
			}
			const auto o = at(off, 101.0 + 45.0), n = at(on, 101.0 + 45.0);
			std::printf("stream paused after a jump: as before %.0f units past the fort at speed %.0f; snapping %.1f units, speed %.1f\n",
				Dist(o.pose.rootPos, fort), Len(o.velocity), Dist(n.pose.rootPos, fort), Len(n.velocity));
			assert(Dist(o.pose.rootPos, fort) > 50000.0f);
			assert(Same(n.pose.rootPos, fort) && Len(n.velocity) == 0.0f && n.extrapolated && n.jumpTick == 101);
		}
		// the speed beside a jump is the real motion: walking east at 270 a second up to the jump, walking north at 100 after it
		{
			SnapshotBuffer b(SnapshotBuffer::kDelay, true);
			for (std::uint32_t t = 0; t <= 99; t += 3) {
				b.Push(P(t, { gate.x + t / kPoseHz * 270.0f, gate.y, gate.z }), t / kPoseHz);
			}
			for (std::uint32_t t = 101; t <= 140; t += 3) {
				b.Push(P(t, { fort.x, fort.y + (t - 101) / kPoseHz * 100.0f, fort.z }), t / kPoseHz);
			}
			const auto before = at(b, 100.0), justAfter = at(b, 101.1), after = at(b, 102.5);
			assert(std::fabs(before.velocity.x - 270.0f) < 0.5f && std::fabs(before.velocity.y) < 0.01f);
			assert(Same(before.pose.rootPos, { gate.x + 99 / kPoseHz * 270.0f, gate.y, gate.z }));  // (the near side: the last pose before the jump)
			assert(Dist(justAfter.pose.rootPos, fort) < 1.0f && std::fabs(justAfter.velocity.y - 100.0f) < 0.5f && std::fabs(justAfter.velocity.x) < 0.01f);
			assert(std::fabs(after.velocity.y - 100.0f) < 0.5f && Dist(after.pose.rootPos, fort) < 5.0f);
		}
		// a normal walk is the same sample for sample, snapping or not: section 1's jittery arrivals (up to 40 ms), 15 Hz batches, a road
		// with bends at a run (270), then NPC_Sprinting_MT's 500
		{
			SnapshotBuffer off, on(SnapshotBuffer::kDelay, true);
			std::mt19937   rng(769);
			std::uniform_real_distribution<double> jitter(0.0, 0.040);
			std::uint32_t next = 0;
			int           frames = 0;
			Vec3          p{ 1000.0f, -2000.0f, 50.0f };
			for (double now = 0.0; now < 8.0; now += 1.0 / 90.0) {
				while (next / kPoseHz + 0.030 <= now) {
					const std::uint32_t t = next;
					next += 3;
					const float secs = t / kPoseHz, speed = secs < 4.0f ? 270.0f : 500.0f, heading = 0.6f * std::sin(0.4f * secs);
					p = { p.x + std::cos(heading) * speed * 3.0f / kPoseHz, p.y + std::sin(heading) * speed * 3.0f / kPoseHz, p.z + 0.2f };
					const double recv = secs + 0.030 + jitter(rng);
					off.Push(P(t, p), recv);
					on.Push(P(t, p), recv);
				}
				if (off.Empty() || now < 0.5) {
					continue;
				}
				const auto a = off.Sample(now), b = on.Sample(now);
				assert(a.pose.rootPos.x == b.pose.rootPos.x && a.pose.rootPos.y == b.pose.rootPos.y && a.pose.rootPos.z == b.pose.rootPos.z);
				assert(a.velocity.x == b.velocity.x && a.velocity.y == b.velocity.y && a.extrapolated == b.extrapolated && b.jumpTick == 0);
				++frames;
			}
			std::printf("walk, snapping or not: %d frames identical\n", frames);
			assert(frames > 600);
		}
		// the far side arriving late (after the render time passed its tick: the buffer extrapolated the walk past the near side) is
		// shown once it comes, and the jump is reported with the near side every game was told
		{
			SnapshotBuffer b(SnapshotBuffer::kDelay, true);
			for (std::uint32_t t = 0; t <= 99; t += 3) {
				b.Push(P(t, { gate.x + t / kPoseHz * 270.0f, gate.y, gate.z }), t / kPoseHz);
			}
			const auto ex = at(b, 106.0);  // (past the newest, 99: extrapolated along the walk)
			assert(ex.extrapolated && ex.pose.rootPos.x > gate.x + 99 / kPoseHz * 270.0f + 1.0f && ex.jumpTick == 0);
			b.Push(P(101, fort), 101 / kPoseHz);
			b.Push(P(104, fort), 104 / kPoseHz);
			const auto late = at(b, 106.25);
			assert(Same(late.pose.rootPos, fort) && late.jumpTick == 101 && Same(late.jumpFrom.rootPos, { gate.x + 99 / kPoseHz * 270.0f, gate.y, gate.z }));
		}
		// the report outlives the window (kKeep snapshots) and a later jump replaces it; a Reset forgets it
		{
			SnapshotBuffer b(SnapshotBuffer::kDelay, true);
			feed(b);
			assert(at(b, 105.0).jumpTick == 101);
			for (std::uint32_t t = 143; t <= 143 + 3 * 80; t += 3) {
				b.Push(P(t, fort), t / kPoseHz);
			}
			assert(at(b, 300.0).jumpTick == 101);
			b.Push(P(386, gate), 386 / kPoseHz);
			b.Push(P(389, gate), 389 / kPoseHz);
			const auto back = at(b, 388.0);
			assert(back.jumpTick == 386 && Same(back.jumpTo.rootPos, gate) && Same(back.pose.rootPos, gate));
			b.Reset();
			b.Push(P(10, gate), 0.0);
			assert(b.Sample(1.0).jumpTick == 0);
		}
	}

	// 10. (r772; build 442's PC unit suite failed r769's puppet_teleport_test: a draw libstdc++ made and libc++ never did) Two snapshots a
	// game holds side by side are not always two of the sender's batches in a row: a stall, a burst of loss or the render's restart leaves a
	// gap, and over 95 ticks the fort is 6,834 units a second from the gate, under r769's 7400: interpolated. The bound is r769's for one
	// step of the stream and the fastest ground motion after; the jumps are found on a track the render's restarts never empty.
	{
		const Vec3 gate{ 19312.0f, -7424.0f, -3520.0f }, fort{ 6427.0f, -13913.0f, -4988.0f };
		const auto P = [](std::uint32_t tick, Vec3 at) {
			Pose p;
			p.tick = tick;
			p.rootPos = at;
			return p;
		};
		const auto Dist = [](Vec3 a, Vec3 b) { return std::sqrt((a.x - b.x) * (a.x - b.x) + (a.y - b.y) * (a.y - b.y) + (a.z - b.z) * (a.z - b.z)); };
		const auto Same = [&](Vec3 a, Vec3 b) { return Dist(a, b) < 0.01f; };
		const auto Len = [](Vec3 v) { return std::sqrt(v.x * v.x + v.y * v.y + v.z * v.z); };
		const auto Walk = [&](std::uint32_t t) { return Vec3{ gate.x + t / kPoseHz * 270.0f, gate.y, gate.z }; };  // (east at a run)
		const auto at = [](SnapshotBuffer& b, double tick) { return b.Sample(tick / kPoseHz + SnapshotBuffer::kDelay); };
		// the bound: r769's for up to one step of the stream (4 ticks), bit for bit; then 833 a second, Deer_Default_MT's forward run
		for (std::uint32_t k = 0; k <= kStreamStepTicks; ++k) {
			assert(TeleportReach(k) == kTeleportSlack + kTeleportSpeed * (static_cast<float>(k) / kPoseHz));
		}
		assert(std::fabs(TeleportReach(95) - (kTeleportSlack + kTeleportSpeed * 4.0f / kPoseHz + kGroundSpeed * 91.0f / kPoseHz)) < 0.01f);
		assert(IsTeleport(P(826, gate), P(921, fort)));          // (draw 18's step: a teleport now)
		assert(!IsTeleport(P(826, gate), P(921, fort), true));  // (as r769 for an actor the sender flies)
		// no ground motion is a teleport at any gap, the stamp's rounding included (a stamp reads up to a tick short of the time)
		for (std::uint32_t gap = 1; gap <= 45 * 60; ++gap) {
			assert(!IsTeleport(P(1000, {}), P(1000 + gap, { kGroundSpeed * (gap + 1) / kPoseHz, 0.0f, 0.0f })));
		}
		assert(!IsTeleport(P(100, gate), P(100 + 45 * 30, fort)));  // (30 s apart: 481 a second, a walk's: interpolated as before)
		// a stall's burst: the walk to tick 99 on time, the jump at 101, then the stall (ticks 101-160 held), released after the far side's
		// first batch after it (163); each held batch more than a second older than that one restarts the render
		{
			SnapshotBuffer b(SnapshotBuffer::kDelay, true);
			for (std::uint32_t t = 0; t <= 99; t += 3) {
				b.Push(P(t, Walk(t)), t / kPoseHz);
			}
			(void)at(b, 96.5);
			const double release = 163 / kPoseHz + 0.010;
			b.Push(P(163, fort), release);  // (alone: the render holds 99 and 163, a 64-tick step of 14,000 units)
			const auto alone = at(b, 120.0);
			assert(alone.jumpId == 0 && Same(alone.pose.rootPos, Walk(99)));  // (not a point between: the near side as far as it knows)
			for (std::uint32_t t = 101; t <= 160; t += 3) {
				b.Push(P(t, fort), release + 0.001);
			}
			const auto s = at(b, 170.0);
			assert(s.jumpId == 1 && s.jumpFrom.tick == 99 && Same(s.jumpFrom.rootPos, Walk(99)) && s.jumpTo.tick == 101);
		}
		// the near side late: 96, then the far side (101, 104), the render time past them; then 99, the sender's own last place before it
		{
			SnapshotBuffer b(SnapshotBuffer::kDelay, true);
			for (std::uint32_t t = 0; t <= 96; t += 3) {
				b.Push(P(t, Walk(t)), t / kPoseHz);
			}
			b.Push(P(101, fort), 101 / kPoseHz);
			b.Push(P(104, fort), 104 / kPoseHz);
			const auto first = at(b, 105.0);
			assert(first.jumpId == 1 && first.jumpFrom.tick == 96 && first.jumpTo.tick == 101);
			b.Push(P(99, Walk(99)), 105 / kPoseHz);
			const auto refined = at(b, 105.5);
			assert(refined.jumpId == 1 && refined.jumpFrom.tick == 99 && Same(refined.jumpFrom.rootPos, Walk(99)) && refined.jumpTo.tick == 101);
			// the far side's first batch late (after a later one): the same jump, its far side earlier
			SnapshotBuffer c(SnapshotBuffer::kDelay, true);
			for (std::uint32_t t = 0; t <= 99; t += 3) {
				c.Push(P(t, Walk(t)), t / kPoseHz);
			}
			c.Push(P(104, fort), 104 / kPoseHz);
			assert(at(c, 105.0).jumpTo.tick == 104);
			c.Push(P(101, fort), 105 / kPoseHz);
			const auto earlier = at(c, 105.5);
			assert(earlier.jumpId == 1 && earlier.jumpFrom.tick == 99 && earlier.jumpTo.tick == 101);
		}
		// late poses into the track's front half (a short track: a deque insert there moves its begin; r772's first build read begin()
		// before the insert in one expression and GCC 13 on the PC indexed garbage): the near side late, then one older than all the track
		{
			SnapshotBuffer b(SnapshotBuffer::kDelay, true);
			b.Push(P(96, Walk(96)), 96 / kPoseHz);
			for (std::uint32_t t = 101; t <= 107; t += 3) {
				b.Push(P(t, fort), t / kPoseHz);
			}
			const auto first = at(b, 108.0);
			assert(first.jumpId == 1 && first.jumpFrom.tick == 96 && first.jumpTo.tick == 101);
			b.Push(P(99, Walk(99)), 108 / kPoseHz);  // (index 1 of 5)
			const auto refined = at(b, 108.5);
			assert(refined.jumpId == 1 && refined.jumpFrom.tick == 99 && refined.jumpTo.tick == 101);
			b.Push(P(90, Walk(90)), 109 / kPoseHz);  // (index 0: older than all; its step to 96 is the walk)
			const auto older = at(b, 109.0);
			assert(older.jumpId == 1 && older.jumpFrom.tick == 99 && Same(older.pose.rootPos, fort));
		}
		// never back across a crossed jump: crossed at 101, then a straggler 80 ticks old restarts the render (its clock found anew from
		// it, behind): the sample is the far side, no speed, not the walk again
		{
			SnapshotBuffer b(SnapshotBuffer::kDelay, true);
			for (std::uint32_t t = 0; t <= 99; t += 3) {
				b.Push(P(t, Walk(t)), t / kPoseHz);
			}
			for (std::uint32_t t = 101; t <= 140; t += 3) {
				b.Push(P(t, fort), t / kPoseHz);
			}
			assert(at(b, 120.0).jumpId == 1);
			b.Push(P(60, Walk(60)), 141 / kPoseHz);
			const auto back = b.Sample(141 / kPoseHz + SnapshotBuffer::kDelay);
			assert(back.jumpId == 1 && Same(back.pose.rootPos, fort) && Len(back.velocity) == 0.0f);
		}
		// before the render's front: a restart that keeps only the far side's batches while the render time is before the jump shows the
		// track's place at the render time, never the far side early
		{
			SnapshotBuffer b(SnapshotBuffer::kDelay, true);
			for (std::uint32_t t = 0; t <= 99; t += 3) {
				b.Push(P(t, Walk(t)), t / kPoseHz);
			}
			(void)at(b, 90.0);
			b.Push(P(150, fort), 150 / kPoseHz);          // (the far side out of a stall)
			b.Push(P(101, fort), 150 / kPoseHz + 0.001);  // (an older one after it: the render restarts on 101 alone, its clock from 101)
			const auto s = b.Sample(150 / kPoseHz + 0.001 + SnapshotBuffer::kDelay - 0.2);  // (render time 92: 0.2 s before 101)
			assert(s.jumpId == 0 && !Same(s.pose.rootPos, fort) && Same(s.pose.rootPos, Walk(90)));  // (the track's newest place at or before it)
		}
		// a Reset forgets the jump; the next one gets a new number
		{
			SnapshotBuffer b(SnapshotBuffer::kDelay, true);
			for (std::uint32_t t = 0; t <= 99; t += 3) {
				b.Push(P(t, gate), t / kPoseHz);
			}
			b.Push(P(101, fort), 101 / kPoseHz);
			assert(at(b, 102.0).jumpId == 1);
			b.Reset();
			for (std::uint32_t t = 0; t <= 99; t += 3) {
				b.Push(P(t, gate), t / kPoseHz);
			}
			assert(at(b, 98.0).jumpId == 0);
			b.Push(P(101, fort), 101 / kPoseHz);
			assert(at(b, 102.0).jumpId == 2);
		}
		// the Corrector after a Reset is a fresh one: it forgets the old velocity (r769's jump reset kept it: 5 units past the far side)
		{
			Corrector c;
			(void)c.Apply({ 0.0f, 0.0f, 0.0f }, { 458.0f, 0.0f, 0.0f }, 0.0);
			(void)c.Apply({ 5.0f, 0.0f, 0.0f }, { 458.0f, 0.0f, 0.0f }, 0.011);
			c.Reset();
			(void)c.Apply({ 100.0f, -5000.0f, 0.0f }, {}, 0.022);
			const Vec3 next = c.Apply({ 100.0f, -5000.0f, 0.0f }, {}, 0.033);
			assert(next.x == 100.0f && next.y == -5000.0f && c.ErrorLength() == 0.0f);
		}
		std::printf("teleport (r772): the bound over a gap (draw 18's 95-tick step a teleport), the track through a stall's restarts, late near and far "
					"sides, never back across a jump, nothing early before the render's front, a new number after a Reset, a fresh Corrector\n");
	}

	std::printf("interp tests: OK\n");
	return 0;
}
