// Two-bone IK tests on a synthetic arm. Asserts stay on in Release builds.
#undef NDEBUG
#include "sk/ik/TwoBone.h"

#include <cassert>
#include <cstdio>

using namespace sk::ik;

static float Near(const V3& a, const V3& b) { return (a - b).Length(); }

int main()
{
	// A right arm hanging down: shoulder at 140 units, elbow 30 below, hand 25 below that.
	const V3 s{ 20, 0, 140 }, e{ 20, 0, 110 }, h{ 20, 0, 85 };
	const V3 pole{ 1, -0.6f, -1 };  // out, back, down
	int      worstCase = 0;
	float    worstErr = 0.0f;
	const V3 targets[] = { { 20, 30, 150 }, { 40, 20, 180 }, { 0, 35, 120 }, { 45, 10, 100 }, { -10, 40, 160 }, { 20, 5, 135 } };
	for (int i = 0; i < 6; ++i) {
		const auto sol = SolveTwoBone(s, e, h, targets[i], pole);
		assert(sol.ok);
		// Apply like the engine adapter does: rotate the chain about the shoulder, then about the elbow.
		const V3 e2 = s + sol.upper * (e - s);
		const V3 h1 = s + sol.upper * (h - s);
		const V3 h2 = e2 + sol.fore * (h1 - e2);
		assert(Near(e2, sol.elbow) < 1e-3f);                     // elbow where solved
		assert(std::fabs((e2 - s).Length() - 30.0f) < 1e-3f);    // bone lengths preserved
		assert(std::fabs((h2 - e2).Length() - 25.0f) < 1e-3f);
		const float err = Near(h2, targets[i]);
		if (err > worstErr) { worstErr = err; worstCase = i; }
		// Bends towards the pole: the elbow's offset off the shoulder->hand line points the pole's way.
		const V3 dir = (sol.reach - s).Unit();
		const V3 off = (sol.elbow - s) - dir * (sol.elbow - s).Dot(dir);
		const V3 polePerp = pole - dir * pole.Dot(dir);
		assert(off.Dot(polePerp) >= 0.0f);
	}
	std::printf("reachable targets: worst hand error %.4f units (case %d)\n", worstErr, worstCase);
	assert(worstErr < 0.1f);

	// Out of reach: the arm points straight at the target, fully extended (no NaNs, no flips).
	{
		const V3   far{ 20, 200, 140 };
		const auto sol = SolveTwoBone(s, e, h, far, pole);
		const V3   e2 = s + sol.upper * (e - s), h1 = s + sol.upper * (h - s), h2 = e2 + sol.fore * (h1 - e2);
		assert(sol.ok && std::fabs(Near(h2, s) - 55.0f * 0.999f) < 0.05f);
		assert(((h2 - s).Unit() - (far - s).Unit()).Length() < 1e-3f);
	}
	// Target at the shoulder: clamped to the minimum reach, still finite.
	{
		const auto sol = SolveTwoBone(s, e, h, s + V3{ 0, 0.001f, 0 }, pole);
		assert(sol.ok && sol.elbow.x == sol.elbow.x);
	}
	// Pole parallel to the reach direction: falls back to a sensible bend instead of NaN.
	{
		const auto sol = SolveTwoBone(s, e, h, { 20, 0, 100 }, { 0, 0, -1 });
		assert(sol.ok && sol.elbow.x == sol.elbow.x && sol.elbow.z == sol.elbow.z);
	}
	std::printf("ik tests: OK\n");
	return 0;
}
