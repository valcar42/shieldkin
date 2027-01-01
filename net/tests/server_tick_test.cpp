// (round 447) The games follow the server's one clock (sk/net/ServerTick.h): the tick estimator from kTimeSync answers, and the time
// of day as a function of the estimated server tick. Built and run by tools/test/test_server_tick.py. Exit 0 when all pass.

#include "sk/net/ServerTick.h"

#include <cmath>
#include <cstdio>
#include <random>

using namespace sk::net::servertick;

static int g_fail = 0, g_pass = 0;
static void Check(bool a_ok, const char* a_what, double a_got = 0.0)
{
	if (a_ok) {
		++g_pass;
	} else {
		++g_fail;
		std::printf("FAIL %s (got %.6f)\n", a_what, a_got);
	}
}

// The server: started at true time `start`; its main loop runs every tick the wall clock owes, a few ms late (a pass's lag).
struct Server
{
	double start{ 0.0 };
	double scale{ 1.0 };  // (r645) a FAST RUN's time scale: the server's seconds a true second
	double TrueSecs(double a_t) const { return (a_t - start) * scale; }
	std::uint64_t TickAt(double a_t, double a_lag) const
	{
		const double s = TrueSecs(a_t) - a_lag;
		return s <= 0.0 ? 0 : static_cast<std::uint64_t>(s * kHz);
	}
};

// A game: its own clock reads true time + `epoch`; its link has a base one-way delay and a jitter each way.
struct Game
{
	double       epoch{}, base{}, jitter{};
	double       joined{};  // true time it connected
	std::mt19937 rng;
	TickClock    clock;
	double       nextPing{};

	Game(double a_epoch, double a_base, double a_jitter, double a_joined, std::mt19937 a_rng) :
		epoch(a_epoch), base(a_base), jitter(a_jitter), joined(a_joined), rng(a_rng) {}

	double Local(double a_t) const { return a_t + epoch; }

	// Runs pings from `nextPing` up to true time `a_until` against `a_srv`.
	void Run(const Server& a_srv, double a_until)
	{
		std::uniform_real_distribution<double> j(0.0, jitter), lag(0.0, 0.005);
		while (nextPing <= a_until) {
			const double t0 = nextPing;
			const double up = base + j(rng), down = base + j(rng);
			const std::uint64_t tick = a_srv.TickAt(t0 + up, lag(rng));
			clock.AddSample(Local(t0), tick, Local(t0 + up + down));
			nextPing = t0 + clock.PingInterval();
		}
	}
};

int main()
{
	// 1. Convergence: after the window's answers (16) over a jittery link the estimate is within one tick of the truth, and stays so.
	{
		Server srv{ 100.0 };
		Game   g{ 5000.0, 0.040, 0.060, 101.0, std::mt19937(7) };
		g.nextPing = g.joined;
		g.Run(srv, g.joined + 16 * 0.2);
		double worst = 0.0;
		for (double t = g.joined + 3.3; t < g.joined + 60.0; t += 0.037) {
			g.Run(srv, t);
			worst = (std::max)(worst, std::fabs(g.clock.ServerSeconds(g.Local(t)) * kHz - srv.TrueSecs(t) * kHz));
		}
		Check(g.clock.Synced() && g.clock.Samples() >= 16, "synced after 16 answers");
		std::printf("convergence: worst %.2f ticks over 57 s (40 ms + 0..60 ms each way)\n", worst);
		Check(worst <= 1.0, "within one tick of the server's tick after 16 answers (40 ms + 0..60 ms jitter each way)", worst);
	}
	// 2. Monotonic: read every 5 ms for a minute over a very jittery link, the estimate never runs backwards.
	{
		Server srv{ 0.0 };
		Game   g{ -300.0, 0.020, 0.150, 2.0, std::mt19937(11) };
		g.nextPing = g.joined;
		double last = 0.0;
		bool   mono = true;
		for (double t = g.joined; t < g.joined + 60.0; t += 0.005) {
			g.Run(srv, t);
			const double s = g.clock.ServerSeconds(g.Local(t));
			mono = mono && s >= last;
			last = s;
		}
		Check(mono, "never runs backwards (a reading every 5 ms, 20 ms + 0..150 ms jitter)");
	}
	// 3. A server restart: its tick starts again at 0. The estimator sees it in the next answer and follows the new server (within
	// one tick after the window refills); without that it would hold the old server's tick.
	{
		Server srv{ 0.0 };
		Game   g{ 77.0, 0.030, 0.030, 1.0, std::mt19937(3) };
		g.nextPing = g.joined;
		g.Run(srv, 40.0);
		srv.start = 40.5;  // the new server's life
		g.nextPing = 41.0;  // the game reconnects
		g.Run(srv, 41.0 + 16 * 0.2 + 1.0);
		const double t = 46.0;
		const double err = std::fabs(g.clock.ServerSeconds(g.Local(t)) * kHz - srv.TrueSecs(t) * kHz);
		Check(g.clock.Resets() == 1, "a restart starts the estimator afresh once", static_cast<double>(g.clock.Resets()));
		Check(err <= 1.0, "follows the restarted server's tick within one tick", err);
		Check(g.clock.ServerTick(g.Local(t)) < 54 * 6, "the old server's tick is not held", static_cast<double>(g.clock.ServerTick(g.Local(t))));
	}
	// 4. Game time from the tick equals the server's function for the same tick: clock.rs `reading(now)` with now = epoch + t / 54
	// (ServerClock::unix) and `at` = epoch + T / 54 is days + (now - at) * scale / 86400.
	{
		const double epoch = 1765000000.0, days = 12.5, scale = 20.0;
		const std::uint64_t T = 810;
		double worst = 0.0;
		for (std::uint64_t t = T; t < T + 54 * 3600; t += 7) {
			const double server = days + ((epoch + t / 54.0) - (epoch + T / 54.0)) * scale / 86400.0;
			worst = (std::max)(worst, std::fabs(DaysAt(days, T, scale, Secs(static_cast<double>(t))) - server));
		}
		Check(worst < 1e-9, "the time of day at a tick is the server's for that tick (to 1e-9 days, 0.1 ms of game time)", worst);
		Check(DaysAt(days, T, scale, Secs(static_cast<double>(T + 54))) - days - scale / 86400.0 < 1e-12, "a second of ticks is `scale` game seconds");
	}
	// 5. Two games, different latencies and join times, each told the clock once (A at its tick, B on join at another tick): at every
	// moment they show the same time of day as the server for the same tick, within one tick's worth of game time.
	{
		const double days0 = 12.5, scale = 20.0;
		Server srv{ 0.0 };
		auto   reading = [&](std::uint64_t t) { return days0 + Secs(static_cast<double>(t)) * scale / 86400.0; };  // seeded at tick 0
		Game   a{ 1234.0, 0.005, 0.010, 0.5, std::mt19937(21) }, b{ -999.0, 0.110, 0.080, 7.3, std::mt19937(22) };
		a.nextPing = a.joined, b.nextPing = b.joined;
		// what each was sent: (days, tick) when the server sent it, and when it arrived
		const std::uint64_t tA = srv.TickAt(1.0, 0.0), tB = srv.TickAt(b.joined + 0.2, 0.0);
		const double        arrA = 1.0 + a.base, arrB = b.joined + 0.2 + b.base + b.jitter;
		const double        oneTick = scale / kHz / 86400.0;  // game days in one tick
		double worst = 0.0, worstOld = 0.0, worstAB = 0.0;
		for (double t = 12.0; t < 70.0; t += 0.013) {
			a.Run(srv, t), b.Run(srv, t);
			const double da = TargetDays(reading(tA), scale, true, tA, true, a.clock.Synced(), a.clock.ServerSeconds(a.Local(t)), t - arrA);
			const double db = TargetDays(reading(tB), scale, true, tB, true, b.clock.Synced(), b.clock.ServerSeconds(b.Local(t)), t - arrB);
			const double oa = TargetDays(reading(tA), scale, false, 0, true, true, 0.0, t - arrA);  // the old rule: from the arrival
			const double ob = TargetDays(reading(tB), scale, false, 0, true, true, 0.0, t - arrB);
			const double truth = days0 + srv.TrueSecs(t) * scale / 86400.0;  // the server's clock at this instant (its tick's reading, unquantized)
			worstAB = (std::max)(worstAB, std::fabs(da - db));
			worst = (std::max)(worst, (std::max)(std::fabs(da - truth), std::fabs(db - truth)));
			worstOld = (std::max)(worstOld, std::fabs(oa - ob));
		}
		std::printf("two games: A-B worst %.3f game s; ", worstAB * 86400.0);
		std::printf("two games: worst %.3f game s from the server by the tick (one tick is %.3f), %.3f by the arrival (the old rule)\n", worst * 86400.0, oneTick * 86400.0,
			worstOld * 86400.0);
		Check(worstAB <= oneTick, "two games with different latencies and join times are within one tick's worth of each other", worstAB * 86400.0);
		Check(worst <= oneTick, "each game with different latencies and join times shows the server's time of day for the same instant within one tick's worth", worst * 86400.0);
		Check(worstOld > oneTick, "(the old rule, from the arrival, does not: the baseline shows the gap)", worstOld * 86400.0);
	}
	// 6. Fallbacks: an old server (no tick in the message, no tick in the answer), the gate off, or no answer yet: from the arrival.
	{
		const double d = 3.25, s = 20.0;
		const double byArrival = d + 10.0 * s / 86400.0;
		Check(TargetDays(d, s, false, 0, true, true, 999.0, 10.0) == byArrival, "an old server's time (no tick): from the arrival");
		Check(TargetDays(d, s, true, 54, false, true, 999.0, 10.0) == byArrival, "gate off: from the arrival");
		Check(TargetDays(d, s, true, 54, true, false, 999.0, 10.0) == byArrival, "no sync answer yet: from the arrival");
		Check(TargetDays(d, s, true, 54, true, true, 11.0, 10.0) == DaysAt(d, 54, s, 11.0), "tick and estimate: by the tick");
		TickClock c;
		Check(!c.Synced() && c.ServerSeconds(5.0) == 0.0 && c.ServerTick(5.0) == 0, "never fed (an old server's answers carry no tick): not synced");
		c.AddSample(1.0, 100, 4.5);  // slower than kMaxRtt: says nothing
		Check(!c.Synced(), "a 3.5 s round trip is ignored");
	}
	// 7. (r645) A FAST RUN: the server's clock runs N game seconds a true second. Told N, the estimate follows it within one tick, never
	// backwards; not told (the estimator at 1), it does not (it keeps resetting: the server's clock runs away from it).
	for (const double n : { 2.0, 3.0 }) {
		Server srv{ 100.0, n };
		Game   told{ 5000.0, 0.040, 0.060, 101.0, std::mt19937(11) }, blind{ 5000.0, 0.040, 0.060, 101.0, std::mt19937(11) };
		told.clock.SetScale(n);
		told.nextPing = blind.nextPing = told.joined;
		told.Run(srv, told.joined + 16 * 0.2);
		blind.Run(srv, blind.joined + 16 * 0.2);
		double worst = 0.0, worstBlind = 0.0, last = 0.0;
		bool   back = false;
		for (double t = told.joined + 3.3; t < told.joined + 60.0; t += 0.037) {
			told.Run(srv, t);
			blind.Run(srv, t);
			const double s = told.clock.ServerSeconds(told.Local(t));
			back = back || s < last;
			last = s;
			worst = (std::max)(worst, std::fabs(s * kHz - srv.TrueSecs(t) * kHz));
			worstBlind = (std::max)(worstBlind, std::fabs(blind.clock.ServerSeconds(blind.Local(t)) * kHz - srv.TrueSecs(t) * kHz));
		}
		std::printf("time scale x%.0f: worst %.2f ticks told, %.2f not told; ", n, worst, worstBlind);
		Check(worst <= 1.5 * n && !back, "a FAST RUN's server clock (x2, x3) told to the game: its estimate is within one real tick's worth, never backwards", worst);
		Check(worstBlind > 10.0, "(not told, the estimator at 1 does not follow it: the baseline)", worstBlind);
		Check(told.clock.Scale() == n, "the scale is kept");
	}
	{
		TickClock c;
		c.SetScale(0.5);
		Check(c.Scale() == 1.0, "a scale under 1 (or over 8) is 1");
		c.AddSample(1.0, 54, 1.1);
		c.SetScale(1.0);
		Check(c.Samples() == 1, "setting the same scale keeps the window (1 is today's estimator)");
		c.SetScale(2.0);
		Check(c.Samples() == 0 && c.Scale() == 2.0, "a new scale starts the estimate afresh");
	}
	std::printf("%d passed, %d failed\n", g_pass, g_fail);
	return g_fail ? 1 : 0;
}
