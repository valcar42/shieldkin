// Delivery and timeline tests (sk/net/Delivery.h, sk/net/Timeline.h; docs/design/delivery.md). Asserts stay on in Release builds.
#undef NDEBUG
#include "sk/net/Delivery.h"
#include "sk/net/Interp.h"
#include "sk/net/Protocol.h"
#include "sk/net/Timeline.h"

#include <cassert>
#include <cmath>
#include <cstdio>
#include <random>
#include <string>
#include <vector>

using namespace sk::net;
using namespace sk::net::delivery;

namespace
{
	// A ping through a link with a one-way base delay, jitter, and occasional queueing spikes (asymmetric on purpose).
	double ConvergedError(double a_trueOffset, double a_drift, double a_base, double a_jitter, unsigned a_seed, int a_pings, std::size_t* a_steps = nullptr)
	{
		std::mt19937                           rng(a_seed);
		std::uniform_real_distribution<double> j(0.0, a_jitter);
		std::uniform_real_distribution<double> u(0.0, 1.0);
		timeline::ClockSync                    c;
		double                                 local = 100.0, worst = 0.0;
		for (int i = 0; i < a_pings; ++i) {
			const double up = a_base + j(rng) + (u(rng) < 0.1 ? 0.3 : 0.0);  // 10% of pings stuck behind a 300 ms queue
			const double down = a_base + j(rng);
			const double t0 = local;
			const double server = (t0 + up) * (1.0 + a_drift) + a_trueOffset;  // the server's clock drifts against ours
			const double t1 = t0 + up + down;
			c.AddSample(t0, server, t1);
			for (double t = t1; t < t0 + 1.0; t += 0.1) {
				c.ServerNow(t);  // the game asks every frame-ish; slewing happens here
			}
			local = t0 + 1.0;
			if (i > a_pings / 2) {
				worst = (std::max)(worst, std::fabs(c.ServerNow(local) - (local * (1.0 + a_drift) + a_trueOffset)));
			}
		}
		if (a_steps) {
			*a_steps = c.Steps();
		}
		return worst;
	}
}

int main()
{
	// 1. Clock offset converges under jitter and spikes to within (asymmetry + jitter)/2-ish, and drift is absorbed by slewing.
	{
		std::size_t steps = 0;
		const double e1 = ConvergedError(1234.5, 0.0, 0.030, 0.020, 1, 60, &steps);
		std::printf("clock: 30 ms +- 20 ms jitter, 10%% spikes: worst error %.1f ms after convergence, %zu steps\n", e1 * 1000, steps);
		assert(e1 < 0.020 && steps == 1);  // one step (the first sample); every later correction slewed
		const double e2 = ConvergedError(-50.0, 50e-6, 0.080, 0.060, 2, 120);  // 50 ppm drift, a poor link
		std::printf("clock: 80 ms +- 60 ms, 50 ppm drift: worst error %.1f ms\n", e2 * 1000);
		assert(e2 < 0.045);
	}
	// 2. ServerNow never goes backwards within a session, even when a better estimate steps it back by more than kStep (the first
	//    sample came through a 900 ms one-way queue); a new session (Reset) starts a new timeline.
	{
		timeline::ClockSync c;
		c.AddSample(0.0, 0.9 + 500.0, 0.92);  // offset read as ~500.44 (true: 500.0)
		const double a = c.ServerNow(1.0);
		for (int i = 0; i < 4; ++i) {
			c.AddSample(1.0 + i, 1.0 + i + 0.01 + 500.0, 1.02 + i);  // fast, symmetric pings: 500.0
		}
		const double b = c.ServerNow(1.1);
		assert(b >= a && c.Steps() == 2 && std::fabs(c.Offset() - 500.0) < 0.01);
		assert(c.ServerNow(3.0) > b && std::fabs(c.ServerNow(6.0) - 506.0) < 0.01);  // held, then on time again
		c.Reset();
		c.AddSample(10.0, 3.0, 10.02);  // the server restarted: its clock is 3 now
		assert(std::fabs(c.ServerNow(10.02) - 3.0) < 0.05);
		assert(timeline::ToTick(1.0) == 45 && std::fabs(timeline::ToSeconds(90) - 2.0) < 1e-9);
		// a ping slower than kMaxRtt is ignored
		timeline::ClockSync d;
		d.AddSample(0.0, 5.0, 3.0);
		assert(!d.Synced());
	}
	// 3. (tick, sender, seq) is a total order.
	{
		using timeline::Stamp;
		assert(timeline::Before(Stamp{ 10, 5 }, 2, Stamp{ 11, 1 }, 1));
		assert(timeline::Before(Stamp{ 10, 5 }, 1, Stamp{ 10, 1 }, 2));
		assert(timeline::Before(Stamp{ 10, 1 }, 1, Stamp{ 10, 2 }, 1));
		assert(!timeline::Before(Stamp{ 10, 2 }, 1, Stamp{ 10, 2 }, 1));
	}
	// 4. The late / future policy.
	{
		const Policy fact{};
		const Policy swing{ 2.0, 0.5 };
		const double pb = 100.0;  // playback at 100 s
		assert(Decide(0, pb, Kind::kFact, fact).action == Action::kNow);           // unstamped: on arrival, as before
		assert(Decide(timeline::ToTick(100.5), 0.0, Kind::kFact, fact).action == Action::kNow);  // not synced yet: on arrival
		auto d = Decide(timeline::ToTick(100.5), pb, Kind::kEvent, swing);
		assert(d.action == Action::kHold && std::fabs(d.at - 100.5) < 0.03);       // ahead: held to its tick
		d = Decide(timeline::ToTick(110.0), pb, Kind::kFact, fact);
		assert(d.action == Action::kClamp && d.at == 102.0);                       // too far ahead: clamped
		assert(Decide(timeline::ToTick(99.8), pb, Kind::kEvent, swing).action == Action::kNow);   // a little late: now
		assert(Decide(timeline::ToTick(98.0), pb, Kind::kEvent, swing).action == Action::kDrop);  // a stale swing: dropped
		assert(Decide(timeline::ToTick(10.0), pb, Kind::kFact, fact).action == Action::kNow);     // a fact is never too late
	}
	// 5. Holder: held to its tick, applied in (tick, sender, seq) order across what arrived out of order on different channels.
	{
		Holder<std::string> h(16);
		std::vector<std::string> log;
		auto apply = [&](std::uint64_t, std::string& o) {
			log.push_back(o);
			return Try::kApplied;
		};
		// arrival order: the death (reliable, fast) before the swing that preceded it (stream, slower)
		h.Put(EventKey(1, 7), 1, { 4502, 7 }, timeline::ToSeconds(4502), 1e9, "dead");
		h.Put(EventKey(1, 6), 1, { 4500, 6 }, timeline::ToSeconds(4500), 1e9, "swing");
		h.Put(EventKey(2, 1), 2, { 4500, 1 }, timeline::ToSeconds(4500), 1e9, "other");
		assert(h.Drain(timeline::ToSeconds(4499), 0.0, 100, apply) == 0 && log.empty());  // nothing due
		assert(h.Drain(timeline::ToSeconds(4510), 0.0, 100, apply) == 3);
		assert((log == std::vector<std::string>{ "swing", "other", "dead" }));
	}
	// 6. Holder: a target that isn't here waits (no head-of-line blocking of the others), a kick retries it at once, expiry
	//    forgets it, the same key replaces (latest wins), a budget bounds the work per drain, the cap bounds memory.
	{
		Holder<int> h(4, 0.5);
		bool        loaded = false;
		int         applied = 0;
		auto apply = [&](std::uint64_t k, int& v) {
			if (k == FactKey("dead", 0x43788) && !loaded) {
				return Try::kWait;
			}
			applied += v;
			return Try::kApplied;
		};
		h.Put(FactKey("dead", 0x43788), 1, { 10, 1 }, 0.0, 90.0, 1);
		h.Put(FactKey("dead", 0x1111), 1, { 11, 2 }, 0.0, 90.0, 10);
		h.Drain(1.0, 1.0, 100, apply);
		assert(applied == 10 && h.Size() == 1 && h.Stats().waited == 1);  // the other one was not blocked
		loaded = true;
		h.Drain(1.0, 1.1, 100, apply);
		assert(applied == 10);  // retry is paced (0.5 s) ...
		h.Kick(FactKey("dead", 0x43788));
		h.Drain(1.0, 1.2, 100, apply);
		assert(applied == 11 && h.Size() == 0);  // ... unless the target just loaded
		// expiry
		h.Put(FactKey("dead", 0x2), 1, {}, 0.0, 5.0, 100);
		loaded = false;
		h.Put(FactKey("dead", 0x43788), 1, {}, 0.0, 5.0, 1);
		h.Drain(1.0, 2.0, 100, apply);
		assert(applied == 111 && h.Size() == 1);
		h.Drain(1.0, 6.0, 100, apply);
		assert(h.Size() == 0 && h.Stats().expired == 1);
		// replace
		h.Put(FactKey("lock", 0x9), 1, {}, 0.0, 50.0, 1000);
		h.Put(FactKey("lock", 0x9), 1, {}, 0.0, 50.0, 2000);
		assert(h.Size() == 1 && h.Stats().replaced == 1);
		h.Drain(1.0, 7.0, 100, apply);
		assert(applied == 2111);
		// cap: the one that expires soonest goes; a newcomer that would expire sooner than all is refused
		for (std::uint32_t i = 0; i < 4; ++i) {
			assert(h.Put(FactKey("x", i), 1, {}, 50.0, 100.0 + i, 0));
		}
		assert(h.Put(FactKey("x", 99), 1, {}, 50.0, 200.0, 0) && h.Size() == 4 && !h.Contains(FactKey("x", 0)));
		assert(!h.Put(FactKey("x", 98), 1, {}, 50.0, 1.0, 0) && h.Stats().evicted == 2);
		// budget: at most n applies per drain
		Holder<int> b(1000);
		for (std::uint32_t i = 0; i < 500; ++i) {
			b.Put(FactKey("y", i), 1, { i + 1, i + 1 }, 0.0, 100.0, 1);
		}
		int n = 0;
		b.Drain(1.0, 1.0, 64, [&](std::uint64_t, int&) { ++n; return Try::kApplied; });
		assert(n == 64 && b.Size() == 436);
		// clear: a restarted server's old run's facts all go (DeathRelay ForgetOldRun); nothing of them is applied after
		assert(b.Clear() == 436 && b.Size() == 0 && !b.Contains(FactKey("y", 499)));
		n = 0;
		b.Drain(1.0, 2.0, 1000, [&](std::uint64_t, int&) { ++n; return Try::kApplied; });
		assert(n == 0);
	}
	// 7. Seen: once per id, bounded.
	{
		Seen s(3);
		assert(s.First(1) && !s.First(1) && s.First(2) && s.First(3) && s.First(4));
		assert(s.Size() == 3 && s.First(1));  // 1 was forgotten (bounded), so it reads as new again
	}
	// 8. Recent: a resume replay applies only what the drop lost; a message legitimately sent twice and received once is applied
	//    once more; outside the window everything is news.
	{
		Recent r(60.0, 100);
		const std::string a = "door 1", b = "dead 43788", c = "sound 7";
		r.Note(Fnv1a(a), 1.0);
		r.Note(Fnv1a(c), 2.0);
		// the server replays a, b, c, c (it sent c twice; the second c and b were lost in the drop)
		assert(r.Twin(Fnv1a(a), 3.0));   // skip
		assert(!r.Twin(Fnv1a(b), 3.0));  // apply
		assert(r.Twin(Fnv1a(c), 3.0));   // skip (the first c)
		assert(!r.Twin(Fnv1a(c), 3.0));  // apply (the second c)
		r.Note(Fnv1a(a), 10.0);
		assert(!r.Twin(Fnv1a(a), 80.0));  // too long ago to be a twin
	}
	// 9. A ModEvent may carry a stamp (tick, seq) after its payload; one without decodes as unstamped, and old decoders ignore it.
	{
		ModEvent m{ 3, kBroadcast, "shieldkin.death", "dead", "00043788" };
		auto     plain = Encode(m);
		auto     back = DecodeModEvent(plain.data(), plain.size());
		assert(back && back->tick == 0 && back->seq == 0);
		m.tick = 4502;
		m.seq = 7;
		auto stamped = Encode(m);
		assert(stamped.size() == plain.size() + 8);
		back = DecodeModEvent(stamped.data(), stamped.size());
		assert(back && back->tick == 4502 && back->seq == 7 && back->payload == "00043788");
	}
	// 10. Corrections without pops: a body walking at 200 u/s is extrapolated; late data says it is 60 units further back. Raw, the render
	//     would jump 60 units in one frame; corrected, no frame moves it more than its own motion plus a fraction of the error, the error is
	//     gone within ~0.3 s, and a teleport (> 512 units) snaps at once.
	{
		Corrector c;
		const double dt = 1.0 / 90.0;
		double       t = 0.0;
		Vec3         prev = c.Apply({ 0, 0, 0 }, { 200, 0, 0 }, t);
		float        x = 0.0f, worstStep = 0.0f;
		for (int i = 1; i < 180; ++i) {
			t += dt;
			x += 200.0f * static_cast<float>(dt);
			const float sampled = i == 45 ? x - 60.0f : (i > 45 ? x - 60.0f : x);  // at frame 45 the truth arrives: 60 units back
			if (i == 45) x -= 60.0f;
			const Vec3 shown = c.Apply({ sampled, 0, 0 }, { 200, 0, 0 }, t);
			worstStep = (std::max)(worstStep, std::fabs(shown.x - prev.x));
			prev = shown;
		}
		std::printf("corrector: worst step %.2f units/frame (motion alone %.2f); error left %.3f\n", worstStep, 200.0 * dt, c.ErrorLength());
		assert(worstStep < 15.0f);  // never the 60-unit pop: at most a sixth of it in a frame (dt / kTau), plus its own motion
		assert(c.ErrorLength() < 0.5f);                    // and converged
		Corrector d;
		d.Apply({ 0, 0, 0 }, {}, 0.0);
		const Vec3 tp = d.Apply({ 5000, 0, 0 }, {}, 0.011);
		assert(tp.x == 5000.0f && d.ErrorLength() == 0.0f);  // a teleport is shown at once
	}
	// 11. Optimistic actions: a seat taken at once is given back when the server refuses it (another player won), kept when granted, given
	//     back when nobody answers in time; a class that moves items is never optimistic.
	{
		struct Seat { std::uint32_t furniture; bool wasSitting; };
		Optimistic<Seat> o;
		assert(o.Begin(1, "sit", { 0x000A1, false }, 0.0));
		assert(o.Begin(2, "door", { 0x000B2, false }, 0.0));
		assert(o.Begin(3, "mount", { 0x000C3, false }, 0.0));
		assert(!o.Begin(4, "take", { 0, false }, 0.0) && !o.Begin(5, "cont", { 0, false }, 0.0) && !o.Begin(6, "talk", { 0, false }, 0.0));
		const auto undo = o.Deny(1);
		assert(undo && undo->furniture == 0x000A1);  // refused: stand up
		assert(!o.Deny(1));                           // settled already
		assert(o.Grant(2) && !o.Grant(2));            // granted: kept (a repeat grant changes nothing)
		auto late = o.Expire(5.0);
		assert(late.size() == 1 && late[0].furniture == 0x000C3 && o.Open() == 0);  // no answer: undone
		assert(o.Committed() == 1 && o.Undone() == 2);
	}
	std::printf("delivery: all passed\n");
	return 0;
}
